// Every 30 seconds the daemon tells the guest what time it is and how much room the Mac's disk has left, and hears
// how the guest is doing. It doesn't wait that long when the Mac has just woken up, when macOS says that a disk is
// running low, or when a connection to the guest ends for no reason.
use crate::disk::{self, size, Room};
use crate::problems::Problems;
use crate::{log, Paths};
use std::future::Future;
use std::io::{Error, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{unix::AsyncFd, Interest};
use tokio::sync::{watch, Notify};

const BEAT: isize = 30;
const FRESH: Duration = Duration::from_secs(1);
// So many beats without an answer are no coincidence.
const SILENT: u32 = 3;
const LITTLE: u64 = 3_000_000_000;
const NOTHING: u64 = 20_000_000;
const ENOUGH: u64 = 1_000_000_000;

pub struct Pulse {
    events: AsyncFd<OwnedFd>,
    wanted: Notify,
    beats: watch::Sender<u64>,
    /// The guest's name for its present start.
    boot: OnceLock<String>,
}

/// Why only a new VM helps.
pub enum Ended {
    /// Linux in the VM has started over by itself, after a crash. macOS doesn't say so.
    StartedOver,
    /// Linux has given Docker's disk up after an error, and there's reason to believe that it works again.
    CanBeWritten,
    /// The drive with Firdock's folder has been unplugged.
    DriveGone,
}

/// What the guest says about itself.
#[derive(Debug, PartialEq)]
struct Guest<'a> {
    boot: &'a str,
    free: u64,
    all: u64,
    read_only: bool,
    /// Not the disk's size limits it, but the room on the Mac.
    by_mac: bool,
}

fn parse(said: &str) -> Option<Guest<'_>> {
    let mut words = said.strip_prefix("ok ")?.split(' ');
    let boot = words.next()?;
    Some(Guest { boot, free: words.next()?.parse().ok()?, all: words.next()?.parse().ok()?, read_only: words.next()? == "ro", by_mac: words.next()? == "mac" })
}

impl Pulse {
    pub fn new() -> Result<Pulse> {
        let queue = unsafe { OwnedFd::from_raw_fd(libc::kqueue()) };
        let event = |filter, flags, data| libc::kevent { ident: 1, filter, flags: libc::EV_ADD | libc::EV_CLEAR, fflags: flags, data, udata: std::ptr::null_mut() };
        // This time goes on while the Mac sleeps, so a beat is due as soon as it wakes up.
        let what = [event(libc::EVFILT_TIMER, libc::NOTE_SECONDS | libc::NOTE_MACH_CONTINUOUS_TIME, BEAT), event(libc::EVFILT_FS, 0, 0)];
        if unsafe { libc::kevent(queue.as_raw_fd(), what.as_ptr(), 2, std::ptr::null_mut(), 0, std::ptr::null()) } != 0 {
            return Err(Error::last_os_error());
        }
        // Safe: the queue is ours, and AsyncFd keeps it open for as long as it's registered. It can only be read.
        let events = unsafe { AsyncFd::register_with_interest(queue, Interest::READABLE) }?;
        Ok(Pulse { events, wanted: Notify::new(), beats: watch::Sender::new(0), boot: OnceLock::new() })
    }

    /// Something about the VM seems wrong.
    pub fn check(&self) {
        self.wanted.notify_one();
    }

    /// Waits for a beat from now on, so what's known is up to date.
    pub async fn fresh(&self) {
        let mut beats = self.beats.subscribe();
        self.check();
        let _ = tokio::time::timeout(FRESH, beats.changed()).await;
    }

    async fn next(&self) {
        tokio::select! {
            _ = self.wanted.notified() => {}
            ready = self.events.readable() => {
                let Ok(mut ready) = ready else { return };
                let mut events: [libc::kevent; 8] = unsafe { std::mem::zeroed() };
                let at_once = libc::timespec { tv_sec: 0, tv_nsec: 0 };
                unsafe { libc::kevent(self.events.as_raw_fd(), std::ptr::null(), 0, events.as_mut_ptr(), 8, &at_once) };
                ready.clear_ready();
            }
        }
    }

    /// Goes on for as long as the guest lives. `tell` sends it a line and returns its answer. `cuts` is how often the
    /// guest says that it has given back deleted space.
    pub async fn follow<F: Future<Output = std::result::Result<String, String>>>(&self, p: &Paths, problems: &Problems, cuts: impl Fn() -> u64, tell: impl Fn(String) -> F) -> Ended {
        let mut silent = 0;
        loop {
            // First, because the guest must know that the size isn't older than that.
            let cuts = cuts();
            let room = disk::room(&p.data);
            match &room {
                None if !std::path::Path::new(&p.home).exists() => return Ended::DriveGone,
                None => problems.found("deleted", format!("Docker's disk {} has been deleted, and only lives on while this VM runs. Copy what you need out of your containers and volumes before Firdock stops", p.data)),
                Some(_) => {}
            }
            let disk = room.as_ref().map(|r| format!(" {} {} {cuts}", r.grow, r.taken)).unwrap_or_default();
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            match tell(format!("time {} {}{disk}", now.as_secs(), now.subsec_nanos())).await {
                Ok(said) => {
                    silent = 0;
                    problems.solved("silent", "the VM answers again");
                    if let Some(g) = parse(&said) {
                        if self.boot.get_or_init(|| g.boot.to_string()) != g.boot {
                            return Ended::StartedOver;
                        }
                        if let Some(room) = &room {
                            about_disks(problems, &g, room);
                            if g.read_only && room.grow > ENOUGH {
                                return Ended::CanBeWritten;
                            }
                        }
                    }
                }
                Err(_) => silent += 1,
            }
            if silent == SILENT {
                let since = log::now("%H:%M");
                problems.found("silent", format!("The VM hasn't answered since about {since}. If that doesn't change, start it again: firdock stop; firdock start"));
            }
            log::shorten(&p.daemon_log);
            log::shorten(&p.console_log);
            self.beats.send_modify(|n| *n += 1);
            self.next().await;
        }
    }
}

const PRUNE: &str = "docker system prune";

fn about_disks(problems: &Problems, g: &Guest, room: &Room) {
    let mac = match g.free {
        _ if g.read_only || !g.by_mac => None,
        f if f < NOTHING => Some(format!("This Mac's disk is full: {} left, and Firdock leaves the last bit to macOS. Containers get \"no space left on device\" until there's more. Free some space on the Mac, or remove what Docker doesn't need: {PRUNE}", size(room.left))),
        f if f < LITTLE => Some(format!("This Mac's disk is almost full: containers can save {} more. Free some space on the Mac, or remove what Docker doesn't need: {PRUNE}", size(f))),
        _ => None,
    };
    // Only if it's the disk's own size that is used up.
    let own = (!g.by_mac && !g.read_only && g.free < (g.all / 50).min(LITTLE)).then(|| {
        let gib = (g.all >> 30) + 1;
        let how = if g.free < NOTHING { "full".into() } else { format!("almost full, with {} left", size(g.free)) };
        format!("Docker's disk of {} is {how}. Remove what you don't need ({PRUNE}), or make it larger: firdock stop; FIRDOCK_DISK_GIB={} firdock start", size(g.all), gib * 2)
    });
    let broken = g.read_only.then(|| format!("Docker's disk can't be written any more, because this Mac's disk {}. What was saved before is safe. As soon as there's room again, Docker starts again by itself", if room.grow > 0 { "had an error" } else { "is full" }));
    for (about, text, over) in [("mac disk", mac, "this Mac's disk has room again"), ("disk", own, "Docker's disk has room again"), ("read-only", broken, "Docker's disk can be written again")] {
        match text {
            Some(t) => problems.found(about, t),
            None => problems.solved(about, over),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn answers_from_older_guests_say_nothing() {
        assert_eq!(parse("ok"), None);
        assert_eq!(parse("ok abc 10 20 rw mac"), Some(Guest { boot: "abc", free: 10, all: 20, read_only: false, by_mac: true }));
        assert!(parse("ok abc 10 20 ro own").is_some_and(|g| g.read_only && !g.by_mac));
    }

    #[test]
    fn a_full_disk_is_told_apart() {
        let gb = 1_000_000_000;
        let say = |free, read_only, by_mac| {
            let p = Problems::default();
            about_disks(&p, &Guest { boot: "", free, all: 137 * gb, read_only, by_mac }, &Room { grow: free, left: free + 2 * gb, taken: 0 });
            p.list()
        };
        assert!(say(100 * gb, false, false).is_empty() && say(50 * gb, false, true).is_empty());
        assert!(say(0, false, true)[0].starts_with("This Mac's disk is full: 2.0 GB left"));
        assert!(say(gb, false, true)[0].starts_with("This Mac's disk is almost full: containers can save 1.0 GB more"));
        assert!(say(gb, false, false)[0].starts_with("Docker's disk of 137 GB is almost full, with 1.0 GB left"));
        assert!(say(0, false, false)[0].starts_with("Docker's disk of 137 GB is full. ") && say(0, false, false)[0].contains("FIRDOCK_DISK_GIB=256 "));
        assert_eq!(say(0, true, true).len(), 1);
    }

    #[tokio::test]
    async fn a_guest_that_started_over_is_noticed() {
        // A folder that isn't there would be a drive that's gone, and on a Mac without Firdock it isn't.
        let folder = std::env::temp_dir().join(format!("firdock-pulse-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut p = Paths::new();
        p.home = folder.display().to_string();
        p.data = format!("{}/data.img", p.home);
        let (pulse, problems, boots) = (Pulse::new().unwrap(), Problems::default(), Mutex::new(vec!["b", "a", "a"]));
        let tell = |line: String| {
            assert!(line.starts_with("time "));
            let boot = boots.lock().unwrap().pop().unwrap();
            async move { Ok(format!("ok {boot} 100000000000 137000000000 rw own")) }
        };
        let follow = pulse.follow(&p, &problems, || 0, tell);
        let ask = async {
            pulse.fresh().await;
            pulse.fresh().await;
        };
        // Without being asked, it would take half a minute.
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(follow, ask) }).await.unwrap();
        assert!(boots.lock().unwrap().is_empty());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
