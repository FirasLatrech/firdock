// Docker's settings as the user wrote them (daemon.json): checking them before they count, restarting Docker for
// them, and doing without them when Docker doesn't start that way. A mistake in there may cost a setting, but
// never Docker itself.
use crate::{late, DAEMON_JSON, DOCKER_SOCK};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::watch;

const BUILT_IN: &str = "/etc/docker/daemon.json";
/// Docker may also fail for another reason, which is over by the next time.
const TRIES: u32 = 2;
// Containers get 10 seconds to stop, and Docker waits for them.
const PATIENCE: Duration = Duration::from_secs(90);

/// The settings that Docker didn't start with. Others, or the same ones after a restart, get a new chance.
static REFUSED: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static FAILED: AtomicU32 = AtomicU32::new(0);
static RESTARTING: AtomicBool = AtomicBool::new(false);
/// Moves when Docker answers for the first time since it was started, and when its settings are refused.
static NEWS: LazyLock<watch::Sender<u32>> = LazyLock::new(|| watch::Sender::new(0));

fn own() -> Option<Vec<u8>> {
    std::fs::read(DAEMON_JSON).ok()
}

/// The settings Docker is to start with.
pub fn current() -> late::Settings {
    let parse = |file: &[u8]| late::Settings::parse(file, DOCKER_SOCK);
    let mut mine = own();
    if mine.is_some() && *REFUSED.lock().unwrap() == mine {
        mine = None;
    }
    let settings = mine.and_then(|m| parse(&m).or_else(|| {
        refuse(m);
        None
    }));
    settings.or_else(|| parse(&std::fs::read(BUILT_IN).ok()?)).or_else(|| parse(b"")).expect("Docker takes an empty file")
}

fn refuse(own: Vec<u8>) {
    eprintln!("agent: Docker doesn't start with the settings in daemon.json, so it does without them");
    // For the log, where it says what's wrong with them.
    let _ = std::process::Command::new("dockerd").args(["--validate", "--config-file", DAEMON_JSON]).status();
    *REFUSED.lock().unwrap() = Some(own);
    news();
}

fn news() {
    NEWS.send_modify(|n| *n += 1);
    crate::state::changed();
}

pub fn refused() -> bool {
    REFUSED.lock().unwrap().is_some()
}

/// Called each time before Docker is started.
pub fn starting() {
    if FAILED.fetch_add(1, Ordering::SeqCst) >= TRIES && !refused() {
        own().into_iter().for_each(refuse);
    }
}

/// Docker has answered.
pub fn serving() {
    FAILED.store(0, Ordering::SeqCst);
    // If it was off when it was asked to start again, nothing has used this up.
    RESTARTING.store(false, Ordering::SeqCst);
    news();
}

/// Whether Docker has just stopped because it was asked to start again.
pub fn restarting() -> bool {
    RESTARTING.swap(false, Ordering::SeqCst)
}

/// Has Docker itself look at settings that the Mac put next to the ones in use.
pub async fn check(name: &str) -> Result<(), String> {
    let file = format!("/mnt/firdock/{}", name.rsplit('/').next().unwrap_or_default());
    let out = Command::new("dockerd").args(["--validate", "--config-file", &file]).output().await.map_err(|e| e.to_string())?;
    let said = String::from_utf8_lossy(&out.stderr).trim().replace(&file, "daemon.json");
    if out.status.success() { Ok(()) } else { Err(said.lines().last().unwrap_or("Docker doesn't take these settings").into()) }
}

/// Restarts Docker, and nothing else in the VM. Returns once it answers again, or why it doesn't take its settings.
pub async fn restart() -> Result<(), String> {
    *REFUSED.lock().unwrap() = None;
    FAILED.store(0, Ordering::SeqCst);
    // It starts by itself when it's needed.
    if !crate::docker_wanted() {
        return Ok(());
    }
    RESTARTING.store(true, Ordering::SeqCst);
    crate::stop_docker().await;
    let mut news = NEWS.subscribe();
    match tokio::time::timeout(PATIENCE, news.changed()).await {
        Ok(_) if !refused() => Ok(()),
        Ok(_) => Err(check(DAEMON_JSON).await.err().unwrap_or("Docker stopped right after it was started".into())),
        Err(_) => Err("Docker doesn't answer".into()),
    }
}
