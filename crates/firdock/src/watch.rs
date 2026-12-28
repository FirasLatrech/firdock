// Tells the guest what changes in the Mac folders its containers use.
//
// Apple's file server never tells the VM that a file changed on the Mac. The guest's kernel hears it from
// here instead (image/kernel/patches): it raises the events that file watchers in containers wait for, and
// forgets what it had cached about that file. In return it may trust its cache for much longer than Apple's
// one second, but only while this side promises that nothing goes unnoticed. That promise, the lease, runs
// out by itself after 15 seconds, and isn't renewed when no container needs it.
//
// macOS reports a change about 10 ms after it was made, and has no way to ask for everything so far. So when
// a command from the Mac could depend on a change just made, the lease is suspended first. Then a marker
// file is written: changes are reported in order, so once the marker is, everything before it was too, and
// the lease goes on with nothing lost.
//
// It also reports what was written to a file only when the file is closed. A log or a database can stay open
// for days, so files that some program has open for writing are found (writers.rs) and watched one by one.
//
// Which changes count as what follows Kiri's watcher (Apache-2.0, github.com/libracoder/kiri).
use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_void, CStr, CString};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use dispatch2::{DispatchQoS, DispatchQueue, DispatchRetained, GlobalQueueIdentifier};
use crate::moves::{self, Move, Renamed};
use crate::owner;
use crate::writers::Writers;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

const SHARE: &str = "/mnt/mac";
const RENEW: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 5000 });
// How soon after a change to look again for files that are open for writing.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
// A marker that hasn't come back by now was lost.
const MARKER_LATE: Duration = Duration::from_secs(1);
// A command goes ahead without an answer after this long. On an overloaded Mac the guest can take a second or two to
// get its turn, and until it has answered it may still trust something that's out of date.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SEEN: usize = 20_000;
// More changes than this at once are a lot.
const LONG: usize = 32;
// Folders with so much in them that they aren't watched.
const TOO_MUCH: [&str; 4] = ["/", "/Users", "/Volumes", "/private"];

/// What the guest's kernel has to be told, in order: an operation, a tab and a path each.
pub struct Batch {
    pub lines: Vec<String>,
    /// To be answered once the guest has done all of it.
    pub done: Vec<oneshot::Sender<()>>,
}

/// One report by macOS.
struct Change {
    path: String,
    flags: u32,
    /// Its place in the order.
    id: u64,
    /// The number of the file it's about.
    file: u64,
}

enum Message {
    /// The Mac folders that anything in the VM can see now.
    Roots(Vec<String>),
    Changed(Vec<Change>),
    /// Don't trust any cache until everything changed before this has been reported.
    Suspend(oneshot::Sender<()>),
    /// The files that programs on this Mac have open for writing, as of the look with this number.
    Writers(u64, HashSet<String>),
    /// Some of them were written to.
    Written(Vec<String>),
    /// Whether a container has relied on the lease since the last time this was said.
    Used(bool),
    /// One could do with a lease that wasn't renewed.
    Wanted,
}

#[derive(Default)]
struct Shared {
    /// The guest can be told.
    linked: AtomicBool,
    /// Containers use Mac folders.
    folders: AtomicBool,
    /// Milliseconds since the start, for the last change on the Mac and the last connection checked.
    changed: AtomicU64,
    connected: AtomicU64,
    /// The process of the VM. What it writes the guest knows.
    vm: AtomicI32,
}

pub struct Watches {
    tx: Sender<Message>,
    shared: Arc<Shared>,
    start: Instant,
}

impl Watches {
    /// `out` gets what the guest has to know. `markers` is a folder for this alone.
    pub fn new(markers: &str, out: UnboundedSender<Batch>) -> Watches {
        let (tx, rx) = channel();
        let (changed, shared, start) = (tx.clone(), Arc::new(Shared::default()), Instant::now());
        let (markers, s) = (markers.to_string(), shared.clone());
        std::thread::spawn(move || Watcher::new(markers, changed, s, start).run(rx, out));
        Watches { tx, shared, start }
    }

    /// Mac folders as the guest's kernel names them, `/` for all of them.
    pub fn update(&self, roots: Vec<String>) {
        self.shared.folders.store(!roots.is_empty(), Ordering::Relaxed);
        let _ = self.tx.send(Message::Roots(roots));
    }

    pub fn set_vm(&self, pid: i32) {
        self.shared.vm.store(pid, Ordering::Relaxed);
    }

    /// What the guest's agent answers to a batch, or says by itself.
    pub fn heard(&self, line: &str) {
        self.shared.linked.store(true, Ordering::Relaxed);
        if line.starts_with("ok") {
            let _ = self.tx.send(Message::Used(line.contains("used")));
        }
        if line.contains("want") {
            let _ = self.tx.send(Message::Wanted);
        }
    }

    /// To wait for before passing on a command, so it finds every change made before it.
    pub async fn before_command(&self) {
        // A guest that can't be told yet has only just started and cached nothing.
        if self.shared.linked.load(Ordering::Relaxed) {
            let (tx, rx) = oneshot::channel();
            let _ = self.tx.send(Message::Suspend(tx));
            if tokio::time::timeout(ANSWER_TIMEOUT, rx).await.is_err() {
                eprintln!("the VM didn't answer in time, so what comes now may miss the latest changes in Mac folders");
            }
        }
    }

    /// The same for a connection to a port. A request may follow right after a file was saved. But in a steady
    /// stream of them while nothing changes, checking for each one would leave the cache unused all the time.
    pub async fn before_connection(&self) {
        if !self.shared.folders.load(Ordering::Relaxed) {
            return;
        }
        let now = self.start.elapsed().as_millis() as u64;
        let ago = |t: &AtomicU64| now.saturating_sub(t.load(Ordering::Relaxed));
        if ago(&self.shared.changed) > 10_000 && ago(&self.shared.connected) < 100 {
            return;
        }
        self.shared.connected.store(now, Ordering::Relaxed);
        self.before_command().await;
    }
}

/// A Mac folder or file that containers use.
#[derive(Clone, PartialEq, Debug)]
struct Root {
    /// As the guest got to it, below its share. Mac folders ignore case, so this can differ from `mac`.
    guest: String,
    /// As macOS spells it, which is how changes are reported.
    mac: String,
    /// Every change in it is reported.
    whole: bool,
}

impl Root {
    fn new(name: &str, home: &str) -> Root {
        let mac = std::fs::canonicalize(name).ok().and_then(|p| p.to_str().map(String::from));
        // The Library folder changes all the time, so it isn't watched along with a whole home folder.
        let whole = mac.as_ref().is_some_and(|m| !TOO_MUCH.contains(&m.as_str()) && !contains(m, home) && is_local(m));
        Root { guest: format!("{SHARE}{}", name.trim_end_matches('/')), mac: mac.unwrap_or(name.to_string()), whole }
    }

    fn is_watched(&self) -> bool {
        !TOO_MUCH.contains(&self.mac.as_str())
    }

    /// The guest's name for a changed path, if it's here.
    fn guest_path(&self, path: &str) -> Option<String> {
        contains(&self.mac, path).then(|| format!("{}{}", self.guest, &path[self.mac.trim_end_matches('/').len()..]))
    }
}

pub fn contains(folder: &str, path: &str) -> bool {
    path.strip_prefix(folder.trim_end_matches('/')).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Whether nothing in a folder can change without this Mac knowing, as on a network drive.
fn is_local(path: &str) -> bool {
    let Ok(c) = CString::new(path) else { return false };
    let local = |m: &libc::statfs| m.f_flags & libc::MNT_LOCAL as u32 != 0;
    unsafe {
        let mut own: libc::statfs = std::mem::zeroed();
        if libc::statfs(c.as_ptr(), &mut own) != 0 || !local(&own) {
            return false;
        }
        let n = libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT).max(0) as usize + 8;
        let mut all: Vec<libc::statfs> = vec![std::mem::zeroed(); n];
        let n = libc::getfsstat(all.as_mut_ptr(), (n * size_of::<libc::statfs>()) as i32, libc::MNT_NOWAIT);
        n >= 0 && all[..n as usize].iter().all(|m| local(m) || CStr::from_ptr(m.f_mntonname.as_ptr()).to_str().is_ok_and(|on| !contains(path, on)))
    }
}

fn line(op: char) -> String {
    format!("{op}\t{SHARE}")
}

enum Lease {
    /// Changes can go unnoticed.
    Off,
    /// Since then.
    Given(Instant, Renewal),
    /// Nobody uses it, so it's left to run out.
    Lapsed,
    /// A container could do with it again. It only takes this look for files that are open for writing.
    Resuming(u64),
    /// Until all is known that changed before. `again` if something was asked for meanwhile.
    Suspended { until: Until, again: bool },
}

#[derive(Clone, Copy, PartialEq)]
enum Renewal {
    Later,
    /// The guest was asked whether a container still uses it.
    Asked,
    /// One does, so first a look at the files that are open for writing.
    Looking,
}

#[derive(Clone, Copy)]
enum Until {
    /// The look with this number is done.
    Looked(u64),
    /// This marker, written then, is reported.
    Reported(u64, Instant),
}

struct Watcher {
    markers: String,
    marker: u64,
    home: String,
    names: Vec<String>,
    roots: Vec<Root>,
    /// The folder each root was when it was first used. Containers keep it, even if another takes its name.
    folders: HashMap<String, u64>,
    stream: Option<Stream>,
    seen: Seen,
    lease: Lease,
    used: bool,
    writers: Writers,
    /// Something was renamed since the last look for writers, and may have come from elsewhere.
    moved: bool,
    /// When to look for writers, if something has changed since the last time.
    look_at: Option<Instant>,
    looked: Instant,
    tx: Sender<Message>,
    shared: Arc<Shared>,
    start: Instant,
}

impl Watcher {
    fn new(markers: String, tx: Sender<Message>, shared: Arc<Shared>, start: Instant) -> Watcher {
        let _ = std::fs::remove_dir_all(&markers);
        let _ = std::fs::create_dir_all(&markers);
        let real = |p: &str| std::fs::canonicalize(p).ok().and_then(|p| p.to_str().map(String::from));
        let markers = real(&markers).unwrap_or(markers);
        let home = std::env::var("HOME").ok().and_then(|h| real(&h)).unwrap_or("/Users".into());
        let (a, b) = (tx.clone(), tx.clone());
        let writers = Writers::new(move |look, files| drop(a.send(Message::Writers(look, files))), move |files| drop(b.send(Message::Written(files))));
        Watcher {
            markers,
            marker: 0,
            home,
            names: Vec::new(),
            roots: Vec::new(),
            folders: HashMap::new(),
            stream: None,
            seen: Seen::new(),
            lease: Lease::Off,
            used: false,
            writers,
            moved: false,
            look_at: None,
            looked: start,
            tx,
            shared,
            start,
        }
    }

    fn run(mut self, rx: Receiver<Message>, out: UnboundedSender<Batch>) {
        let mut next = None;
        loop {
            let due = match self.lease {
                Lease::Given(at, Renewal::Later) => Some(at + RENEW),
                Lease::Suspended { until: Until::Reported(_, written), .. } => Some(written + MARKER_LATE),
                _ => None,
            };
            let due = due.into_iter().chain(self.look_at).min();
            let message = match (next.take(), due) {
                (Some(m), _) => Ok(m),
                (None, Some(t)) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
                (None, None) => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            let (mut lines, mut done, mut ask) = (Vec::new(), Vec::new(), false);
            match message {
                Ok(Message::Roots(names)) if names == self.names => {}
                Ok(Message::Roots(names)) => {
                    self.names = names;
                    self.follow(&mut lines);
                }
                // Whatever else of the same kind has arrived meanwhile is done along with it.
                Ok(Message::Suspend(tx)) => {
                    done.push(tx);
                    while let Ok(m) = rx.try_recv() {
                        match m {
                            Message::Suspend(tx) => done.push(tx),
                            m => {
                                next = Some(m);
                                break;
                            }
                        }
                    }
                    lines.push(line('S'));
                    match &mut self.lease {
                        Lease::Off => {}
                        Lease::Suspended { again, .. } => {
                            *again = true;
                            lines.push(line('P'));
                        }
                        _ => self.catch_up(&mut lines),
                    }
                }
                Ok(Message::Changed(mut changes)) => {
                    let (mut paths, mut flags, mut ids, mut renamed) = (Vec::new(), HashMap::new(), HashMap::new(), Vec::new());
                    loop {
                        for c in changes {
                            if c.flags & RENAMED != 0 {
                                renamed.push(Renamed { id: c.id, file: c.file, path: c.path.clone() });
                            }
                            ids.insert(c.path.clone(), c.id);
                            flags.entry(c.path.clone()).and_modify(|x| *x |= c.flags).or_insert_with(|| {
                                paths.push(c.path);
                                c.flags
                            });
                        }
                        match rx.try_recv() {
                            Ok(Message::Changed(more)) => changes = more,
                            m => {
                                next = m.ok();
                                break;
                            }
                        }
                    }
                    self.pass_on_moves(renamed, &ids, &mut paths, &mut flags, &mut lines);
                    self.pass_on(&paths, &flags, &mut lines);
                }
                Ok(Message::Written(files)) => self.pass_on(&files, &files.iter().map(|f| (f.clone(), 0)).collect(), &mut lines),
                Ok(Message::Writers(look, files)) => {
                    // What was written before it was watched went unreported.
                    let new = self.writers.watch(files);
                    self.pass_on(&new, &new.iter().map(|f| (f.clone(), 0)).collect(), &mut lines);
                    match self.lease {
                        Lease::Suspended { until: Until::Looked(n), again } if look >= n => self.write_marker(again),
                        Lease::Given(_, Renewal::Looking) => self.give(&mut lines),
                        Lease::Resuming(n) if look >= n => self.give(&mut lines),
                        _ => {}
                    }
                }
                Ok(Message::Used(used)) => {
                    self.used |= used;
                    if let Lease::Given(at, Renewal::Asked) = self.lease {
                        if std::mem::take(&mut self.used) {
                            self.look();
                            self.lease = Lease::Given(at, Renewal::Looking);
                        } else {
                            self.lease = Lease::Lapsed;
                        }
                    }
                }
                // It can also have run out because the Mac or the VM was held up.
                Ok(Message::Wanted) => {
                    if matches!(self.lease, Lease::Lapsed | Lease::Given(..)) {
                        lines.push(line('P'));
                        self.lease = Lease::Resuming(self.look());
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.look_at.is_some_and(|t| t <= Instant::now()) {
                        self.look();
                    }
                    match self.lease {
                        Lease::Given(at, Renewal::Later) if at.elapsed() >= RENEW => {
                            ask = true;
                            self.lease = Lease::Given(at, Renewal::Asked);
                        }
                        Lease::Suspended { until: Until::Reported(_, at), again } if at.elapsed() >= MARKER_LATE => self.write_marker(again),
                        _ => {}
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if (ask || !lines.is_empty() || !done.is_empty()) && out.send(Batch { lines, done }).is_err() {
                return;
            }
        }
    }

    fn give(&mut self, lines: &mut Vec<String>) {
        lines.push(line('L'));
        self.lease = Lease::Given(Instant::now(), Renewal::Later);
    }

    /// Looks for files that are open for writing. The answer comes as a message.
    fn look(&mut self) -> u64 {
        (self.look_at, self.looked) = (None, Instant::now());
        let folders = self.roots.iter().filter(|r| r.is_watched()).map(|r| r.mac.clone()).collect();
        self.writers.look(folders, self.shared.vm.load(Ordering::Relaxed), std::mem::take(&mut self.moved))
    }

    /// Finds out everything that has changed so far, so the lease can go on after that. What's written to a file
    /// that is open comes first: if it's closed by then, that was reported before the marker. What containers
    /// read in the meantime becomes part of the lease (P).
    fn catch_up(&mut self, lines: &mut Vec<String>) {
        lines.push(line('P'));
        self.lease = Lease::Suspended { until: Until::Looked(self.look()), again: false };
    }

    fn write_marker(&mut self, again: bool) {
        let _ = std::fs::remove_file(format!("{}/{}", self.markers, self.marker));
        self.marker += 1;
        // If this fails, say on a full disk, the lease stays suspended and it's tried again.
        let _ = std::fs::write(format!("{}/{}", self.markers, self.marker), "");
        self.lease = Lease::Suspended { until: Until::Reported(self.marker, Instant::now()), again };
    }

    /// Watches what `names` lead to now.
    fn follow(&mut self, lines: &mut Vec<String>) {
        let mut roots: Vec<Root> = self.names.iter().map(|n| Root::new(n, &self.home)).collect();
        self.folders.retain(|n, _| self.names.contains(n));
        for r in &mut roots {
            if let Some(m) = std::fs::metadata(&r.mac).ok().filter(|m| m.is_dir()) {
                let first = *self.folders.entry(r.guest[SHARE.len()..].to_string()).or_insert(m.ino());
                r.whole &= first == m.ino();
            }
        }
        let mut new = false;
        if roots != self.roots {
            new = roots.iter().any(|r| !self.roots.contains(r)) || roots.is_empty();
            // The new stream goes on where the old one is, so nothing falls in between.
            let since = self.stream.as_ref().map(Stream::last_event);
            self.roots = roots;
            self.seen.keep(&self.roots);
            self.stream = self.roots.iter().any(Root::is_watched).then(|| Stream::start(self, since)).flatten();
            self.look();
        }
        let trusted = self.stream.is_some() && self.roots.iter().all(|r| r.whole);
        // A new folder may have been read before it was watched.
        if new || (!trusted && !matches!(self.lease, Lease::Off)) {
            lines.push(line('E'));
            self.lease = Lease::Off;
        }
        if trusted && matches!(self.lease, Lease::Off) {
            self.catch_up(lines);
        }
    }

    /// Passes on what was moved within the watched folders as a move, and takes it out of `paths`. Whatever isn't
    /// certain stays there, and shows up as deleted and created.
    fn pass_on_moves(&mut self, renamed: Vec<Renamed>, ids: &HashMap<String, u64>, paths: &mut Vec<String>, flags: &mut HashMap<String, u32>, lines: &mut Vec<String>) {
        if renamed.len() < 2 {
            return;
        }
        for m in moves::pair(renamed, |p| std::fs::symlink_metadata(p).ok().map(|m| m.ino())) {
            let guests: Vec<(Option<String>, Option<String>)> = self.roots.iter().map(|r| (r.guest_path(&m.from), r.guest_path(&m.to))).collect();
            // From one watched folder to another it's still a move, only with a different name for each.
            let across = || Some((guests.iter().find_map(|g| g.0.clone())?, guests.iter().find_map(|g| g.1.clone())?));
            let mut names: Vec<(String, String)> = guests.iter().filter_map(|(a, b)| Some((a.clone()?, b.clone()?))).collect();
            if names.is_empty() {
                names.extend(across());
            }
            names.sort();
            names.dedup();
            // What a container has mounted has reports of its own when it moves.
            let mounted = self.roots.iter().any(|r| contains(&m.from, &r.mac) || contains(&m.to, &r.mac));
            if names.is_empty() || mounted || m.from.contains('\n') || m.to.contains('\n') {
                continue;
            }
            let Some((ops, now)) = self.seen.moved(&m) else { continue };
            for (old, new) in &names {
                lines.push(format!("R{now}\t{}:{old}{new}", old.len()));
                lines.extend(ops.chars().map(|op| format!("{op}{now}\t{new}")));
            }
            let forget = |p: &String| self.roots.iter().filter_map(|r| r.guest_path(p)).map(|g| format!("X\t{g}")).collect::<Vec<_>>();
            lines.extend(m.through.iter().flat_map(forget));
            // Another file can have the old name by now, which is a change of its own.
            let taken = std::fs::symlink_metadata(&m.from).is_ok_and(|f| f.ino() != m.file);
            paths.retain(|p| *p != m.to && !m.through.contains(p) && (*p != m.from || taken));
            // What was reported below a folder before it moved is found below its new name.
            for p in paths.iter_mut().filter(|p| **p != m.from && contains(&m.from, p) && ids.get(*p).is_none_or(|id| *id < m.id)) {
                let new = format!("{}{}", m.to, &p[m.from.len()..]);
                let f = flags[p] | flags.get(&new).unwrap_or(&0);
                flags.insert(new.clone(), f);
                *p = new;
            }
            paths.sort();
            paths.dedup();
        }
    }

    fn pass_on(&mut self, paths: &[String], flags: &HashMap<String, u32>, lines: &mut Vec<String>) {
        let all = flags.values().fold(0, |a, f| a | f);
        self.moved |= all & RENAMED != 0;
        // What was below a folder that another volume appeared on, or went from, is all different now.
        let mut lost = all & (LOST | MOUNT | UNMOUNT) != 0;
        for path in paths {
            let mut guests: Vec<String> = self.roots.iter().filter_map(|r| r.guest_path(path)).collect();
            guests.sort();
            guests.dedup();
            if guests.is_empty() {
                continue;
            }
            // A line can't hold it, so the guest has to look at everything again.
            if path.contains('\n') {
                lost = true;
                continue;
            }
            // While a folder was elsewhere, nobody watched what's in it.
            lost |= flags[path] & RENAMED != 0 && flags[path] & IS_DIR != 0;
            let (ops, now) = self.seen.look(path, flags[path]);
            for op in ops.chars() {
                let now = if op == 'D' { "" } else { &now };
                lines.extend(guests.iter().map(|g| format!("{op}{now}\t{g}")));
            }
        }
        if !lines.is_empty() {
            self.shared.changed.store(self.start.elapsed().as_millis() as u64, Ordering::Relaxed);
            // Most programs that keep a file open have created or emptied it first.
            self.look_at = self.look_at.or(Some(self.looked + LOOK_AGAIN));
        }
        // What the guest asked before these changes may be answered after them. Saying that there is news
        // tells it which answers are too old to keep. A lot of changes take it a while to work through, up to
        // a fraction of a millisecond each if someone watches the files, so meanwhile it trusts nothing.
        let long = lines.len() > LONG && matches!(self.lease, Lease::Given(..) | Lease::Lapsed);
        if lost {
            lines.insert(0, line('E'));
        } else if long {
            lines.splice(0..0, [line('S'), line('P')]);
        } else if !lines.is_empty() {
            lines.insert(0, line('B'));
        }
        match self.lease {
            _ if long => self.give(lines),
            Lease::Given(..) if lost => self.give(lines),
            Lease::Suspended { until: Until::Reported(m, _), again } if flags.contains_key(&format!("{}/{m}", self.markers)) => match again {
                true => self.catch_up(lines),
                false => self.give(lines),
            },
            _ => {}
        }
        if all & (ROOT_CHANGED | MOUNT | UNMOUNT) != 0 {
            self.follow(lines);
        }
    }
}

/// What a path was when last looked at.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Look {
    dir: bool,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    mode: u32,
}

impl Look {
    fn of(m: &std::fs::Metadata) -> Look {
        Look { dir: m.is_dir(), inode: m.ino(), size: m.size(), modified: (m.mtime(), m.mtime_nsec()), changed: (m.ctime(), m.ctime_nsec()), mode: m.mode() }
    }

    /// For the guest to compare with what it has cached, which can be as new as the change already: above all
    /// when a container made it. Else it would forget all it has just done itself. `=` says that the name still
    /// stands for the same file as before, `~` that it may not.
    fn told(&self, same: bool) -> String {
        let nanos = |(s, n): (i64, i64)| s.wrapping_mul(1_000_000_000).wrapping_add(n);
        format!("{}{:x},{:x},{:x},{:x}", if same { '=' } else { '~' }, self.mode, self.size, nanos(self.modified), nanos(self.changed))
    }
}

/// Every path looked at since watching began. macOS only says that something about a path changed, and
/// repeats what happened to it earlier, so what it was tells what's new.
struct Seen {
    paths: HashMap<String, Look>,
    since: SystemTime,
}

impl Seen {
    fn new() -> Seen {
        Seen { paths: HashMap::new(), since: SystemTime::now() }
    }

    fn keep(&mut self, roots: &[Root]) {
        self.paths.retain(|p, _| roots.iter().any(|r| r.guest_path(p).is_some()));
        if roots.is_empty() {
            *self = Seen::new();
        }
    }

    /// The same for a file or folder that was moved, if the guest can know it by its old name.
    fn moved(&mut self, m: &Move) -> Option<(&'static str, String)> {
        let meta = std::fs::symlink_metadata(&m.to).ok().filter(|f| f.ino() == m.file)?;
        let was = self.paths.get(&m.from).copied().filter(|w| w.inode == m.file);
        let new = meta.created().is_ok_and(|t| t >= self.since);
        // An empty folder can be replaced by another, and two can be exchanged. That's too rare to get right.
        if (was.is_none() && new) || (meta.is_dir() && m.replaced) {
            return None;
        }
        let now = Look::of(&meta);
        self.paths.remove(&m.from);
        let replaced = m.replaced | self.paths.insert(m.to.clone(), now).is_some();
        if now.dir {
            let below: Vec<String> = self.paths.keys().filter(|p| contains(&m.from, p)).cloned().collect();
            for p in below {
                let look = self.paths.remove(&p).unwrap();
                self.paths.insert(format!("{}{}", m.to, &p[m.from.len()..]), look);
            }
        }
        // How editors save, so it's told as a change of the file that was replaced, too.
        let written = was.is_some_and(|w| (w.size, w.modified) != (now.size, now.modified));
        let ops = match was {
            _ if !now.dir && (replaced || written) => "M",
            Some(w) if w.mode != now.mode => "A",
            _ => "",
        };
        Some((ops, format!("{},{}", now.told(false), owner::of(&m.to, now.mode))))
    }

    /// What to tell the guest about a changed path, and how it looks now, if it's there.
    fn look(&mut self, path: &str, flags: u32) -> (&'static str, String) {
        let meta = std::fs::symlink_metadata(path).ok();
        let new = meta.as_ref().is_some_and(|m| m.created().is_ok_and(|t| t >= self.since));
        let now = meta.as_ref().map(Look::of);
        let was = match now {
            Some(l) => {
                if self.paths.len() >= MAX_SEEN && !self.paths.contains_key(path) {
                    self.paths.clear();
                }
                self.paths.insert(path.to_string(), l)
            }
            None => self.paths.remove(path),
        };
        // What didn't come from macOS's events has no flags, so it isn't known if there was a rename as well.
        let same = flags != 0 && flags & (REMOVED | RENAMED) == 0 && was.is_none_or(|w| now.is_some_and(|n| w.inode == n.inode));
        let mut told = now.map(|n| n.told(same)).unwrap_or_default();
        // Files that just had their contents changed, which are most, still have the owner they had.
        if let Some(n) = now.filter(|n| flags & (CREATED | RENAMED | INODE_CHANGED | OWNER_CHANGED | XATTR_CHANGED) != 0 || n.mode & libc::S_ISVTX as u32 != 0) {
            told += &format!(",{}", owner::of(path, n.mode));
        }
        (ops(was, now, new || flags & (CREATED | RENAMED) != 0, flags & (REMOVED | RENAMED) != 0, flags & (INODE_CHANGED | OWNER_CHANGED) != 0), told)
    }
}

/// What to tell the guest: Created, Modified, Attributes, Deleted. Each makes it forget what it had cached
/// about the path, and raises the event of that kind. X only makes it forget.
fn ops(was: Option<Look>, now: Option<Look>, appeared: bool, went: bool, attributes: bool) -> &'static str {
    match (was, now) {
        (None, None) if !went => "X",
        (_, None) => "D",
        (None, Some(n)) => match (n.dir, appeared) {
            (true, true) => "C",
            (true, false) if attributes => "A",
            // Something changed in the folder, which has its own report.
            (true, false) => "X",
            (false, true) => "CM",
            (false, false) => "M",
        },
        (Some(w), Some(n)) if w.dir != n.dir || (n.dir && w.inode != n.inode) => match n.dir {
            true => "DC",
            false => "DCM",
        },
        (Some(w), Some(n)) if n.dir => match w.mode != n.mode {
            true => "A",
            false => "X",
        },
        // Written, or replaced by another file with its name, which is how editors save.
        (Some(w), Some(n)) if (w.inode, w.size, w.modified) != (n.inode, n.size, n.modified) => "M",
        (Some(w), Some(n)) if (w.changed, w.mode) != (n.changed, n.mode) => "A",
        _ => "X",
    }
}

// FSEvents.
const LOST: u32 = 0x1 | 0x2 | 0x4; // must scan again, dropped by us, dropped by the kernel
const HISTORY_DONE: u32 = 0x10;
const ROOT_CHANGED: u32 = 0x20;
const MOUNT: u32 = 0x40;
const UNMOUNT: u32 = 0x80;
const CREATED: u32 = 0x100;
const REMOVED: u32 = 0x200;
const INODE_CHANGED: u32 = 0x400;
const RENAMED: u32 = 0x800;
const OWNER_CHANGED: u32 = 0x4000;
const XATTR_CHANGED: u32 = 0x8000;
const IS_DIR: u32 = 0x2_0000;
const NO_DEFER: u32 = 0x2;
const WATCH_ROOT: u32 = 0x4;
const FILE_EVENTS: u32 = 0x10;
// With the number of the file in each report, which makes them dictionaries.
const CF_TYPES: u32 = 0x1;
const EXTENDED_DATA: u32 = 0x40;
const UTF8: u32 = 0x0800_0100;
const SINT64: isize = 4;

type Ref = *mut c_void;

#[repr(C)]
struct Context {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: Option<extern "C" fn(*const c_void)>,
    describe: *const c_void,
}

type Callback = extern "C" fn(Ref, *mut c_void, usize, Ref, *const u32, *const u64);

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn FSEventStreamCreate(alloc: Ref, callback: Callback, context: *const Context, paths: Ref, since: u64, latency: f64, flags: u32) -> Ref;
    fn FSEventStreamSetExclusionPaths(stream: Ref, paths: Ref) -> u8;
    fn FSEventStreamSetDispatchQueue(stream: Ref, queue: *mut c_void);
    fn FSEventStreamStart(stream: Ref) -> u8;
    fn FSEventStreamGetLatestEventId(stream: Ref) -> u64;
    fn FSEventStreamStop(stream: Ref);
    fn FSEventStreamInvalidate(stream: Ref);
    fn FSEventStreamRelease(stream: Ref);
    fn FSEventsGetCurrentEventId() -> u64;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, len: isize, encoding: u32, external: u8) -> Ref;
    fn CFArrayCreate(alloc: Ref, values: *const Ref, count: isize, callbacks: *const c_void) -> Ref;
    fn CFArrayGetValueAtIndex(array: Ref, i: isize) -> Ref;
    fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
    fn CFStringGetCString(string: Ref, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFNumberGetValue(number: Ref, kind: isize, value: *mut i64) -> u8;
    fn CFRelease(object: Ref);
}

unsafe fn string(s: &str) -> Ref {
    CFStringCreateWithBytes(std::ptr::null_mut(), s.as_ptr(), s.len() as isize, UTF8, 0)
}

unsafe fn array(paths: &[&str]) -> Ref {
    let strings: Vec<Ref> = paths.iter().map(|p| string(p)).filter(|s| !s.is_null()).collect();
    let array = CFArrayCreate(std::ptr::null_mut(), strings.as_ptr(), strings.len() as isize, &raw const kCFTypeArrayCallBacks);
    strings.iter().for_each(|s| CFRelease(*s));
    array
}

struct Listener {
    /// What the path and the number of the file are called in a report.
    keys: [Ref; 2],
    folders: Vec<String>,
    out: Sender<Message>,
    /// Older changes belong to a time when these folders weren't all watched.
    after: u64,
}

/// A running stream. Dropping it stops it.
struct Stream {
    stream: Ref,
    // Callbacks run here, one at a time.
    queue: DispatchRetained<DispatchQueue>,
}

/// The path in a report, unless it isn't text, and the number of the file.
unsafe fn report<'a>(report: Ref, keys: [Ref; 2], buffer: &'a mut [c_char]) -> (Option<&'a str>, u64) {
    let (path, number) = (CFDictionaryGetValue(report, keys[0]), CFDictionaryGetValue(report, keys[1]));
    let mut file = 0;
    if !number.is_null() {
        CFNumberGetValue(number, SINT64, &mut file);
    }
    let text = !path.is_null() && CFStringGetCString(path, buffer.as_mut_ptr(), buffer.len() as isize, UTF8) != 0;
    (text.then(|| CStr::from_ptr(buffer.as_ptr()).to_str().ok()).flatten(), file as u64)
}

extern "C" fn on_changes(_: Ref, listener: *mut c_void, n: usize, reports: Ref, flags: *const u32, ids: *const u64) {
    let (listener, flags, ids) = unsafe { (&*(listener as *const Listener), std::slice::from_raw_parts(flags, n), std::slice::from_raw_parts(ids, n)) };
    let mut changes = Vec::new();
    let mut buffer = [0; 4096];
    for (i, (&f, &id)) in flags.iter().zip(ids).enumerate() {
        // The special ones have no place in the order.
        let special = f & (LOST | ROOT_CHANGED | MOUNT | UNMOUNT) != 0;
        if f & HISTORY_DONE != 0 || (!special && id <= listener.after) {
            continue;
        }
        let (path, file) = unsafe { report(CFArrayGetValueAtIndex(reports, i as isize), listener.keys, &mut buffer) };
        match path {
            Some(p) if special || listener.folders.iter().any(|r| contains(r, p)) => changes.push(Change { path: p.to_string(), flags: f, id, file }),
            Some(_) => {}
            // A name that isn't text can't be passed on, only that something changed.
            None => changes.push(Change { path: String::new(), flags: LOST, id, file }),
        }
    }
    if !changes.is_empty() {
        let _ = listener.out.send(Message::Changed(changes));
    }
}

extern "C" fn release(listener: *const c_void) {
    let listener = unsafe { Box::from_raw(listener as *mut Listener) };
    listener.keys.iter().for_each(|k| unsafe { CFRelease(*k) });
}

impl Stream {
    fn start(w: &Watcher, since: Option<u64>) -> Option<Stream> {
        // Only folders can be watched, so for a single file it's the one it's in.
        let folder = |r: &Root| match Path::new(&r.mac).parent() {
            Some(p) if Path::new(&r.mac).is_file() => p.to_str().unwrap_or("/").to_string(),
            _ => r.mac.clone(),
        };
        let mut folders: HashSet<String> = w.roots.iter().filter(|r| r.is_watched()).map(folder).collect();
        folders.insert(w.markers.clone());
        let library = format!("{}/Library", w.home);
        let quiet = folders.iter().any(|f| contains(f, &w.home)) && !folders.iter().any(|f| contains(&library, f));
        unsafe {
            let after = since.unwrap_or_else(|| FSEventsGetCurrentEventId());
            let paths = array(&folders.iter().map(String::as_str).collect::<Vec<_>>());
            let listener = Box::into_raw(Box::new(Listener { keys: [string("path"), string("fileID")], folders: w.roots.iter().map(|r| r.mac.clone()).chain([w.markers.clone()]).collect(), out: w.tx.clone(), after }));
            let context = Context { version: 0, info: listener.cast(), retain: std::ptr::null(), release: Some(release), describe: std::ptr::null() };
            // From here on the stream owns the listener. No latency: macOS gathers changes for 10 ms as it is.
            let stream = FSEventStreamCreate(std::ptr::null_mut(), on_changes, &context, paths, after, 0.0, FILE_EVENTS | NO_DEFER | WATCH_ROOT | CF_TYPES | EXTENDED_DATA);
            CFRelease(paths);
            if stream.is_null() {
                release(listener.cast());
                eprintln!("couldn't watch the Mac folders of containers for changes");
                return None;
            }
            if quiet {
                let not = array(&[&library]);
                FSEventStreamSetExclusionPaths(stream, not);
                CFRelease(not);
            }
            // macOS drops reports that wait for too long. On a busy Mac they do at normal priority.
            let first = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(DispatchQoS::UserInteractive));
            let s = Stream { stream, queue: DispatchQueue::new_with_target("firdock.watch", None, Some(&first)) };
            FSEventStreamSetDispatchQueue(stream, DispatchRetained::as_ptr(&s.queue).as_ptr().cast());
            // Dropping it cleans up either way.
            (FSEventStreamStart(stream) != 0).then_some(s)
        }
    }

    fn last_event(&self) -> u64 {
        unsafe { FSEventStreamGetLatestEventId(self.stream) }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        struct Send(Ref);
        unsafe impl std::marker::Send for Send {}
        let stream = Send(self.stream);
        // On its own queue, so no callback is running while it goes.
        self.queue.exec_sync(move || {
            let stream = stream;
            unsafe {
                FSEventStreamStop(stream.0);
                FSEventStreamInvalidate(stream.0);
                FSEventStreamRelease(stream.0);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn file(inode: u64, size: u64, modified: i64) -> Option<Look> {
        Some(Look { dir: false, inode, size, modified: (modified, 0), changed: (modified, 0), mode: 0o100644 })
    }

    fn dir(inode: u64, modified: i64) -> Option<Look> {
        Some(Look { dir: true, inode, size: 64, modified: (modified, 0), changed: (modified, 0), mode: 0o40755 })
    }

    #[test]
    fn what_changed_follows_from_before_and_after() {
        assert_eq!(ops(None, file(1, 5, 1), true, false, false), "CM", "a new file");
        assert_eq!(ops(None, file(1, 5, 1), false, false, false), "M", "an old file seen for the first time");
        assert_eq!(ops(file(1, 5, 1), file(1, 6, 2), true, false, false), "M", "written, though macOS still says created");
        assert_eq!(ops(file(1, 5, 1), file(2, 5, 1), false, true, false), "M", "replaced by a save, same size and time");
        assert_eq!(ops(file(1, 5, 1), file(1, 5, 1), true, true, false), "X", "nothing new");
        let mut chmod = file(1, 5, 1);
        chmod.as_mut().unwrap().mode = 0o100755;
        assert_eq!(ops(file(1, 5, 1), chmod, false, false, true), "A");
        assert_eq!(ops(file(1, 5, 1), None, false, true, false), "D");
        assert_eq!(ops(None, None, false, true, false), "D", "gone before it was looked at");
        assert_eq!(ops(None, None, true, false, false), "X");
        assert_eq!(ops(dir(1, 1), dir(1, 2), false, false, false), "X", "a file in it changed");
        assert_eq!(ops(None, dir(1, 1), false, false, true), "A", "an old folder's mode changed");
        assert_eq!(ops(dir(1, 1), dir(2, 1), false, true, false), "DC", "another folder took its name");
        assert_eq!(ops(dir(1, 1), file(2, 5, 1), false, true, false), "DCM");
        assert_eq!(ops(file(1, 5, 1), dir(2, 1), false, true, false), "DC");
    }

    #[test]
    fn paths_are_the_guests() {
        let r = Root { mac: "/Users/me/App".into(), guest: "/mnt/mac/Users/me/app".into(), whole: true };
        assert_eq!(r.guest_path("/Users/me/App/src/a.js").unwrap(), "/mnt/mac/Users/me/app/src/a.js");
        assert_eq!(r.guest_path("/Users/me/App").unwrap(), "/mnt/mac/Users/me/app");
        assert_eq!(r.guest_path("/Users/me/Apple"), None);
        let f = Folder::new("Case");
        let small = f.path().to_lowercase();
        assert_eq!(Root::new(&small, "/Users/me"), Root { mac: f.path(), guest: format!("{SHARE}{small}"), whole: true });
        // All of these may hold something that isn't watched.
        for name in ["/", "/Users", "/Volumes", "/private", "/Users/me", "/no/such/folder"] {
            assert!(!Root::new(name, "/Users/me").whole, "{name}");
        }
    }

    struct Folder(std::path::PathBuf);
    impl Folder {
        fn new(name: &str) -> Folder {
            let f = std::env::temp_dir().canonicalize().unwrap().join(format!("firdock-watch-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&f);
            std::fs::create_dir_all(&f).unwrap();
            Folder(f)
        }
        fn path(&self) -> String {
            self.0.to_str().unwrap().to_string()
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Stands in for the guest: keeps what it's told and answers.
    struct Guest {
        watches: Arc<Watches>,
        /// Whether a container uses what's cached.
        busy: Arc<AtomicBool>,
        told: Arc<Mutex<Vec<Vec<String>>>>,
        renewed: Arc<AtomicU64>,
        read: usize,
        _markers: Folder,
    }

    impl Guest {
        fn new(name: &str) -> Guest {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Batch>();
            let (told, markers) = (Arc::<Mutex<Vec<Vec<String>>>>::default(), Folder::new(&format!("markers-{name}")));
            let watches = Arc::new(Watches::new(&markers.path(), tx));
            let busy = Arc::new(AtomicBool::new(true));
            let renewed = Arc::<AtomicU64>::default();
            let (t, w, b, r) = (told.clone(), watches.clone(), busy.clone(), renewed.clone());
            std::thread::spawn(move || {
                let mut lease = String::new();
                while let Some(batch) = rx.blocking_recv() {
                    if batch.lines == [line('L')] && lease == line('L') {
                        r.fetch_add(1, Ordering::Relaxed);
                    } else if !batch.lines.is_empty() {
                        lease = batch.lines.iter().rev().find(|l| l.ends_with(SHARE) && !l.starts_with(['B', 'P'])).unwrap_or(&lease).clone();
                        t.lock().unwrap().push(batch.lines);
                    }
                    w.heard(if b.load(Ordering::Relaxed) { "ok used" } else { "ok" });
                    batch.done.into_iter().for_each(|d| d.send(()).unwrap_or(()));
                }
            });
            Guest { watches, busy, told, renewed, read: 0, _markers: markers }
        }

        /// What it was told since the last time, once nothing has come for a while.
        fn batches(&mut self) -> Vec<Vec<String>> {
            let mut n = usize::MAX;
            loop {
                std::thread::sleep(Duration::from_millis(400));
                let told = self.told.lock().unwrap();
                if told.len() == n {
                    let new = told[self.read..].to_vec();
                    self.read = n;
                    return new;
                }
                n = told.len();
            }
        }

        /// The same without the lines about the lease, without what raises no event, and without how the files look.
        fn changes(&mut self) -> Vec<String> {
            let short = |l: String| format!("{}\t{}", &l[..1], l.split_once('\t').unwrap().1.replace(SHARE, ""));
            self.batches().concat().into_iter().filter(|l| !l.ends_with(SHARE) && !l.starts_with('X')).map(short).collect()
        }

        fn lease(&mut self) -> String {
            self.batches().concat().iter().filter(|l| l.ends_with(SHARE) && !l.starts_with(['B', 'P'])).map(|l| &l[..1]).collect()
        }
    }

    #[test]
    fn real_changes_reach_the_guest() {
        let f = Folder::new("real");
        let path = f.path();
        std::fs::write(f.0.join("old.txt"), "1").unwrap();
        std::fs::create_dir(f.0.join("sub")).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let mut g = Guest::new("real");
        g.watches.update(vec![path.clone()]);
        assert_eq!(g.lease(), "EL", "nothing cached before is trusted");

        std::fs::write(f.0.join("new.txt"), "1").unwrap();
        let got = g.batches();
        assert!(got.iter().all(|b| b[0] == line('B')), "{got:?}");
        assert!(got.concat().iter().any(|l| l.starts_with("C=81a4,1,") && l.ends_with(&format!("\t{SHARE}{path}/new.txt"))), "{got:?}");
        std::fs::write(f.0.join("new.txt"), "22").unwrap();
        assert_eq!(g.changes(), [format!("M\t{path}/new.txt")]);
        // How editors save.
        std::fs::write(f.0.join("tmp"), "333").unwrap();
        std::fs::rename(f.0.join("tmp"), f.0.join("old.txt")).unwrap();
        assert!(g.changes().iter().any(|l| l.ends_with("/old.txt") && l.starts_with(['M', 'C'])));
        std::fs::set_permissions(f.0.join("sub"), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        assert_eq!(g.changes(), [format!("A\t{path}/sub")]);
        std::fs::remove_file(f.0.join("new.txt")).unwrap();
        assert_eq!(g.changes(), [format!("D\t{path}/new.txt")]);

        // A machine started, and that sees all of the Mac.
        g.watches.update(vec!["/".into(), path.clone()]);
        assert_eq!(g.lease(), "E");
        std::fs::write(f.0.join("later.txt"), "1").unwrap();
        assert!(g.changes().iter().any(|l| l.ends_with("later.txt")));
        g.watches.update(vec![path.clone()]);
        assert_eq!(g.lease(), "L");
        g.watches.update(Vec::new());
        assert_eq!(g.lease(), "E");
    }

    #[test]
    fn the_guest_can_tell_its_own_changes_from_others() {
        let f = Folder::new("same");
        std::fs::write(f.0.join("a"), "1").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let mut g = Guest::new("same");
        g.watches.update(vec![f.path()]);
        g.batches();
        let mut look = |name: &str| g.batches().concat().iter().rev().find(|l| l.ends_with(name)).map(|l| l.split('\t').next().unwrap()[1..].to_string()).unwrap();
        let now = |name: &str, same| {
            let m = std::fs::symlink_metadata(f.0.join(name)).unwrap();
            let nanos = |s: i64, n: i64| s * 1_000_000_000 + n;
            format!("{same}{:x},{:x},{:x},{:x},-", m.mode(), m.size(), nanos(m.mtime(), m.mtime_nsec()), nanos(m.ctime(), m.ctime_nsec()))
        };
        std::fs::write(f.0.join("a"), "22").unwrap();
        assert_eq!(look("/a"), now("a", '='), "written: the name stands for the same file");
        std::fs::create_dir(f.0.join("dir")).unwrap();
        assert_eq!(look("/dir"), now("dir", '='));
        std::fs::write(f.0.join("t"), "333").unwrap();
        std::fs::rename(f.0.join("t"), f.0.join("a")).unwrap();
        assert_eq!(look("/a"), now("a", '~'), "another file took the name");
        std::fs::remove_file(f.0.join("a")).unwrap();
        std::fs::write(f.0.join("a"), "4444").unwrap();
        assert_eq!(look("/a"), now("a", '~'), "deleted and made again");
        std::fs::remove_file(f.0.join("a")).unwrap();
        assert_eq!(look("/a"), "", "nothing to tell of a file that's gone");
    }

    #[test]
    fn a_move_is_told_as_one() {
        let (f, out) = (Folder::new("move"), Folder::new("move-out"));
        std::fs::create_dir_all(f.0.join("dir/in")).unwrap();
        std::fs::create_dir(f.0.join("other")).unwrap();
        for name in ["a", "b", "dir/x", "dir/in/y"] {
            std::fs::write(f.0.join(name), name).unwrap();
        }
        std::thread::sleep(Duration::from_millis(300));
        let mut g = Guest::new("move");
        g.watches.update(vec![f.path()]);
        g.batches();
        let mv = |a: &str, b: &str| std::fs::rename(f.0.join(a), f.0.join(b)).unwrap();
        // Without how the files look, and without what is only forgotten.
        let mut told = || {
            let lines = g.batches().concat();
            let lost = lines.contains(&line('E'));
            let short = |l: &String| format!("{} {}", &l[..1], l.split_once('\t').unwrap().1.replace(SHARE, "").replace(&f.path(), ""));
            let without_length = |l: String| l.split_once(':').map(|(a, b)| format!("{} {b}", &a[..1])).unwrap_or(l);
            let kept: Vec<String> = lines.iter().filter(|l| !l.ends_with(SHARE) && !l.starts_with('X')).map(short).map(without_length).collect();
            (kept.join(", "), lost)
        };
        mv("a", "a2");
        assert_eq!(told(), ("R /a/a2".into(), false));
        mv("a2", "other/a3");
        assert_eq!(told(), ("R /a2/other/a3".into(), false));
        mv("dir", "dir2");
        assert_eq!(told(), ("R /dir/dir2".into(), false), "what's cached of a folder that moved is still good");
        std::fs::write(f.0.join("dir2/in/y"), "changed").unwrap();
        assert_eq!(told(), ("M /dir2/in/y".into(), false));
        // At once, so in the same reports. The folder inside is taken for another one then, which is safe.
        std::fs::write(f.0.join("dir2/in/y"), "before").unwrap();
        mv("dir2/in", "dir2/in2");
        mv("dir2", "dir3");
        std::fs::write(f.0.join("dir3/x"), "after").unwrap();
        let (got, lost) = told();
        assert!(got.contains("R /dir2/dir3") && got.contains("M /dir3/x") && !got.contains("D /dir3,") && !got.contains("D /dir3/x"), "{got}");
        assert!(got.contains("R /dir3/in/dir3/in2") || (got.contains("C /dir3/in2") && lost), "{got}");
        // The outer one first: what was reported below it has a new name when the inner one's turn comes.
        std::fs::write(f.0.join("dir3/in2/y"), "again").unwrap();
        mv("dir3", "dir4");
        mv("dir4/in2", "dir4/in3");
        let (got, lost) = told();
        assert!(got.contains("R /dir3/dir4"), "{got}");
        assert!(got.contains("R /dir4/in2/dir4/in3") || (got.contains("C /dir4/in3") && lost), "{got}");
        // How editors save: the new file was never there for anyone to see.
        std::fs::write(f.0.join("b.tmp"), "new").unwrap();
        mv("b.tmp", "b");
        let (got, _) = told();
        assert!(got.contains("M /b") && !got.contains("R /b.tmp"), "{got}");
        // With a file that has been there for a while, it's a move, and the file it replaced has changed as well.
        mv("other/a3", "b");
        assert_eq!(told(), ("R /other/a3/b, M /b".into(), false));
        std::fs::rename(f.0.join("b"), out.0.join("b")).unwrap();
        assert_eq!(told(), ("D /b".into(), false), "moved out of sight");
        std::fs::rename(out.0.join("b"), f.0.join("b")).unwrap();
        assert_eq!(told().0, "C /b, M /b");
    }

    #[test]
    fn a_folder_that_comes_back_is_not_trusted() {
        let (f, out) = (Folder::new("back"), Folder::new("elsewhere"));
        std::fs::create_dir(f.0.join("src")).unwrap();
        std::fs::write(f.0.join("src/a.js"), "1").unwrap();
        let mut g = Guest::new("back");
        g.watches.update(vec![f.path()]);
        g.batches();
        // The edit happens where nobody watches.
        std::fs::rename(f.0.join("src"), out.0.join("src")).unwrap();
        std::fs::write(out.0.join("src/a.js"), "22").unwrap();
        std::fs::rename(out.0.join("src"), f.0.join("src")).unwrap();
        let got = g.lease();
        assert!(got.contains('E') && got.ends_with('L'), "{got}");
        // Moving a file is covered by its own report.
        std::fs::rename(f.0.join("src/a.js"), out.0.join("a.js")).unwrap();
        std::fs::rename(out.0.join("a.js"), f.0.join("src/a.js")).unwrap();
        let got = g.batches().concat();
        assert!(got.iter().any(|l| l.ends_with("/src/a.js")) && !got.contains(&line('E')), "{got:?}");
    }

    #[test]
    fn a_new_folder_loses_no_changes_of_the_old_one() {
        let (a, b) = (Folder::new("a"), Folder::new("b"));
        let mut g = Guest::new("two");
        g.watches.update(vec![a.path()]);
        g.batches();
        for i in 0..40 {
            std::fs::write(a.0.join(format!("f{i}")), "x").unwrap();
            if i == 20 {
                g.watches.update(vec![a.path(), b.path()]);
            }
        }
        let got = g.changes();
        for i in 0..40 {
            assert!(got.iter().any(|l| l.ends_with(&format!("/f{i}"))), "f{i} went unnoticed: {got:?}");
        }
    }

    #[tokio::test]
    async fn a_command_finds_every_change_before_it() {
        let f = Folder::new("command");
        let mut g = Guest::new("command");
        g.watches.update(vec![f.path()]);
        g.batches();
        let from = g.told.lock().unwrap().len();
        let mut asked = Vec::new();
        for i in 0..60 {
            for k in 0..(i % 4) * 30 {
                std::fs::write(f.0.join(format!("more{k}")), i.to_string()).unwrap();
            }
            std::fs::write(f.0.join(format!("f{i}")), "x").unwrap();
            g.watches.before_command().await;
            // By now it was told not to trust anything.
            asked.push(g.told.lock().unwrap()[from..].concat().len());
            tokio::time::sleep(Duration::from_millis(i % 7 * 5)).await;
        }
        g.batches();
        let told = g.told.lock().unwrap()[from..].concat();
        for (i, at) in asked.into_iter().enumerate() {
            let state = told[..at].iter().rev().find(|l| l.ends_with(SHARE) && !l.starts_with(['B', 'P'])).unwrap();
            let heard = told.iter().position(|l| l.ends_with(&format!("/f{i}"))).unwrap_or_else(|| panic!("f{i} went unnoticed"));
            assert!(heard < at || *state == line('S'), "command {i} trusted the cache");
            let renewed = told[at..].iter().position(|l| *l == line('L')).expect("the lease goes on") + at;
            assert!(heard < renewed, "the lease went on before f{i} was heard of");
        }
        assert_eq!(told.iter().rev().find(|l| l.ends_with(SHARE) && !l.starts_with(['B', 'P'])), Some(&line('L')));
    }

    #[test]
    fn what_a_program_writes_is_passed_on_while_it_keeps_the_file_open() {
        use std::io::Write;
        let f = Folder::new("open");
        std::fs::write(f.0.join("app.log"), "0\n").unwrap();
        std::fs::write(f.0.join("data.db"), "0").unwrap();
        // Open since before anyone watched, as a server's log is.
        let mut log = std::fs::OpenOptions::new().append(true).open(f.0.join("app.log")).unwrap();
        let mut g = Guest::new("open");
        g.watches.update(vec![f.path()]);
        g.batches();
        for _ in 0..2 {
            writeln!(log, "a line").unwrap();
            assert_eq!(g.changes(), [format!("M\t{}/app.log", f.path())]);
        }
        // A database: its journal is reported, which is reason enough to look again.
        let mut db = std::fs::OpenOptions::new().write(true).open(f.0.join("data.db")).unwrap();
        std::fs::write(f.0.join("data.db-journal"), "x").unwrap();
        write!(db, "1").unwrap();
        std::thread::sleep(LOOK_AGAIN);
        let got = g.changes();
        assert!(got.contains(&format!("M\t{}/data.db", f.path())), "{got:?}");
        write!(db, "2").unwrap();
        assert_eq!(g.changes(), [format!("M\t{}/data.db", f.path())]);
    }

    #[test]
    fn a_lease_nobody_uses_is_not_renewed() {
        let f = Folder::new("unused");
        let mut g = Guest::new("unused");
        g.watches.update(vec![f.path()]);
        assert_eq!(g.lease(), "EL");
        let renewed = |g: &Guest| {
            let n = g.renewed.swap(0, Ordering::Relaxed);
            std::thread::sleep(RENEW * 4);
            (n, g.renewed.load(Ordering::Relaxed))
        };
        assert!(renewed(&g).1 >= 2, "a container uses it");
        g.busy.store(false, Ordering::Relaxed);
        renewed(&g);
        assert_eq!(renewed(&g).1, 0, "nobody does");
        // Changes still arrive, and it's given again as soon as a container asks.
        std::fs::write(f.0.join("x"), "1").unwrap();
        assert!(!g.changes().is_empty());
        g.busy.store(true, Ordering::Relaxed);
        g.watches.heard("want");
        std::thread::sleep(Duration::from_millis(300));
        assert!(renewed(&g).1 >= 2);
    }

    #[test]
    fn a_folder_that_was_moved_away_is_not_trusted() {
        let f = Folder::new("moved");
        let (app, old) = (f.0.join("app"), f.0.join("old"));
        std::fs::create_dir(&app).unwrap();
        let mut g = Guest::new("moved");
        let root = app.to_str().unwrap().to_string();
        g.watches.update(vec![root.clone()]);
        assert_eq!(g.lease(), "EL");
        // The container still has the folder that's called `old` now, and changes in there go unnoticed.
        std::fs::rename(&app, &old).unwrap();
        std::fs::create_dir(&app).unwrap();
        assert!(g.lease().ends_with('E'));
        std::fs::write(app.join("x"), "1").unwrap();
        assert!(!g.batches().concat().contains(&line('L')));
        // Once no container has it any more, a new one gets the new folder.
        g.watches.update(Vec::new());
        g.watches.update(vec![root]);
        assert!(g.lease().ends_with('L'));
    }

    #[test]
    fn a_flood_arrives_whole() {
        let f = Folder::new("flood");
        let mut g = Guest::new("flood");
        g.watches.update(vec![f.path()]);
        g.batches();
        for i in 0..3000 {
            std::fs::write(f.0.join(format!("f{i}")), "x").unwrap();
        }
        let mut got = g.batches().concat();
        let heard = |got: &[String]| got.iter().filter_map(|l| l.rsplit_once("/f").map(|(_, n)| n.to_string())).collect::<HashSet<String>>().len();
        // On a busy Mac they come with pauses in between.
        for _ in 0..10 {
            if heard(&got) == 3000 {
                break;
            }
            got.extend(g.batches().concat());
        }
        // While it works through them, the guest trusts nothing.
        assert!(got.contains(&line('S')) && got.iter().rposition(|l| *l == line('L')) > got.iter().rposition(|l| *l == line('S')), "{:?}", &got[..3]);
        // Either macOS reported each one, or it said that it lost some and the guest starts over.
        assert!(heard(&got) == 3000 || got.contains(&line('E')), "{}", heard(&got));
    }

    #[tokio::test]
    async fn a_command_waits_for_a_vm_that_is_slow() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Batch>();
        let (f, markers) = (Folder::new("slow"), Folder::new("markers-slow"));
        let watches = Arc::new(Watches::new(&markers.path(), tx));
        watches.update(vec![f.path()]);
        watches.heard("ok used");
        let answered = Arc::new(AtomicBool::new(false));
        let (w, a) = (watches.clone(), answered.clone());
        std::thread::spawn(move || {
            while let Some(batch) = rx.blocking_recv() {
                if !batch.done.is_empty() {
                    // As long as a busy Mac can keep the VM waiting for its turn.
                    std::thread::sleep(Duration::from_millis(1500));
                    a.store(true, Ordering::Relaxed);
                }
                w.heard("ok used");
                batch.done.into_iter().for_each(|d| d.send(()).unwrap_or(()));
            }
        });
        watches.before_command().await;
        assert!(answered.load(Ordering::Relaxed), "it went ahead while the VM still trusted what it had cached");
    }
}
