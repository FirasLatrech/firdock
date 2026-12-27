// Files that programs on this Mac have open for writing.
//
// macOS reports what was written to a file only once it's closed (watch.rs). So the open files of this user's
// programs are looked through, which takes about 2 ms, and those that are open for writing are watched one by
// one, which reports each write.
use std::collections::{HashMap, HashSet};
use std::ffi::{c_int, c_void, CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// Far more than a project has. Beyond this, those left out are seen as late as without a watch.
const MAX_FILES: usize = 512;
// Writes within this time are passed on together.
const GATHER: Duration = Duration::from_millis(10);
// Caches wait for the result, so it's worth more than one core for a moment.
const THREADS: usize = 4;
const MAX_ELSEWHERE: usize = 20_000;

struct Look {
    number: u64,
    folders: Vec<String>,
    except: i32,
    moved: bool,
}

/// Files that aren't in any of the folders, by device and number. Asking for a path takes the longest.
type Elsewhere = HashSet<(u32, u64)>;

pub struct Writers {
    ask: Sender<Look>,
    asked: u64,
    queue: Arc<OwnedFd>,
    files: Arc<Mutex<HashMap<String, OwnedFd>>>,
}

impl Writers {
    /// `found` gets the number of a look and its result, `written` the watched files that were written to.
    pub fn new(found: impl Fn(u64, HashSet<String>) + Send + 'static, written: impl Fn(Vec<String>) + Send + 'static) -> Writers {
        let (ask, looks) = channel::<Look>();
        std::thread::spawn(move || {
            let (mut elsewhere, mut folders) = (Elsewhere::new(), Vec::new());
            while let Ok(mut look) = looks.recv() {
                // One look answers everyone who asked before it.
                while let Ok(l) = looks.try_recv() {
                    look = Look { moved: look.moved || l.moved, ..l };
                }
                if look.moved || look.folders != folders || elsewhere.len() > MAX_ELSEWHERE {
                    elsewhere.clear();
                    folders = look.folders;
                }
                found(look.number, open_for_writing(&folders, look.except, &mut elsewhere));
            }
        });
        let queue = Arc::new(unsafe { OwnedFd::from_raw_fd(libc::kqueue()) });
        let files = Arc::<Mutex<HashMap<String, OwnedFd>>>::default();
        let (q, f) = (queue.clone(), files.clone());
        std::thread::spawn(move || loop {
            let mut events: [libc::kevent; 64] = unsafe { std::mem::zeroed() };
            let n = unsafe { libc::kevent(q.as_raw_fd(), std::ptr::null(), 0, events.as_mut_ptr(), 64, std::ptr::null()) };
            if n < 0 {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            let fds: HashSet<RawFd> = events[..n as usize].iter().map(|e| e.ident as RawFd).collect();
            let paths: Vec<String> = f.lock().unwrap().iter().filter(|(_, fd)| fds.contains(&fd.as_raw_fd())).map(|(p, _)| p.clone()).collect();
            if !paths.is_empty() {
                written(paths);
            }
            std::thread::sleep(GATHER);
        });
        Writers { ask, asked: 0, queue, files }
    }

    /// Looks for files in `folders` that any program but `except` has open for writing. `moved` says that some
    /// may have come there since the last look. Returns the look's number.
    pub fn look(&mut self, folders: Vec<String>, except: i32, moved: bool) -> u64 {
        self.asked += 1;
        let _ = self.ask.send(Look { number: self.asked, folders, except, moved });
        self.asked
    }

    /// Watches exactly these files. Returns those that weren't watched before.
    pub fn watch(&mut self, found: HashSet<String>) -> Vec<String> {
        let mut files = self.files.lock().unwrap();
        files.retain(|p, _| found.contains(p));
        let mut new = Vec::new();
        for path in found {
            if files.contains_key(&path) || files.len() >= MAX_FILES {
                continue;
            }
            let Ok(c) = CString::new(path.as_str()) else { continue };
            let fd = unsafe { libc::open(c.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
            if fd < 0 {
                continue;
            }
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let change = libc::kevent {
                ident: fd.as_raw_fd() as usize,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: libc::NOTE_WRITE | libc::NOTE_EXTEND,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            if unsafe { libc::kevent(self.queue.as_raw_fd(), &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) } == 0 {
                files.insert(path.clone(), fd);
                new.push(path);
            }
        }
        new
    }
}

const PROC_UID_ONLY: u32 = 4;
const PROC_PIDLISTFDS: c_int = 1;
const PROC_PIDFDVNODEINFO: c_int = 1;
const PROC_PIDFDVNODEPATHINFO: c_int = 2;
const VNODE: u32 = 1;
const FWRITE: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct OpenFile {
    fd: i32,
    kind: u32,
}

#[repr(C)]
struct FileInfo {
    flags: u32,
    status: u32,
    offset: i64,
    kind: i32,
    guard: u32,
}

#[repr(C)]
struct Vnode {
    file: FileInfo,
    vnode: libc::vnode_info,
}

#[repr(C)]
struct VnodePath {
    file: FileInfo,
    vnode: libc::vnode_info_path,
}

/// Asks the kernel about one open file of a process.
unsafe fn about<T>(pid: i32, fd: i32, what: c_int) -> Option<T> {
    let mut t: T = std::mem::zeroed();
    let size = size_of::<T>() as c_int;
    (libc::proc_pidfdinfo(pid, fd, what, (&raw mut t).cast::<c_void>(), size) == size).then_some(t)
}

fn open_for_writing(folders: &[String], except: i32, elsewhere: &mut Elsewhere) -> HashSet<String> {
    if folders.is_empty() {
        return HashSet::new();
    }
    let mut pids = vec![0i32; 16384];
    let n = unsafe { libc::proc_listpids(PROC_UID_ONLY, libc::getuid(), pids.as_mut_ptr().cast(), (pids.len() * 4) as c_int) };
    pids.truncate(n.max(0) as usize / 4);
    pids.retain(|p| *p > 0 && *p != except);
    let (pids, known) = (&pids, &*elsewhere);
    let parts: Vec<_> = std::thread::scope(|s| {
        // Every fourth, because programs with many open files often come together.
        let threads: Vec<_> = (0..THREADS).map(|i| s.spawn(move || look_through(pids.iter().skip(i).step_by(THREADS), folders, known))).collect();
        threads.into_iter().filter_map(|t| t.join().ok()).collect()
    });
    let mut out = HashSet::new();
    for (found, others) in parts {
        out.extend(found);
        elsewhere.extend(others);
    }
    out
}

fn look_through<'a>(pids: impl Iterator<Item = &'a i32>, folders: &[String], known: &Elsewhere) -> (HashSet<String>, Elsewhere) {
    let (mut found, mut others) = (HashSet::new(), Elsewhere::new());
    let mut open = vec![OpenFile { fd: 0, kind: 0 }; 1024];
    for &pid in pids {
        let n = loop {
            let size = std::mem::size_of_val(&open[..]);
            let n = unsafe { libc::proc_pidinfo(pid, PROC_PIDLISTFDS, 0, open.as_mut_ptr().cast(), size as c_int) }.max(0) as usize;
            // All of it used means there may be more.
            if n < size {
                break n / size_of::<OpenFile>();
            }
            open.resize(open.len() * 4, OpenFile { fd: 0, kind: 0 });
        };
        for f in open[..n].iter().filter(|f| f.kind == VNODE) {
            let Some(v) = (unsafe { about::<Vnode>(pid, f.fd, PROC_PIDFDVNODEINFO) }) else { continue };
            let (stat, id) = (&v.vnode.vi_stat, (v.vnode.vi_stat.vst_dev, v.vnode.vi_stat.vst_ino));
            if v.file.flags & FWRITE == 0 || stat.vst_mode & libc::S_IFMT != libc::S_IFREG || known.contains(&id) || others.contains(&id) {
                continue;
            }
            let Some(v) = (unsafe { about::<VnodePath>(pid, f.fd, PROC_PIDFDVNODEPATHINFO) }) else { continue };
            match unsafe { CStr::from_ptr(v.vnode.vip_path.as_ptr().cast()) }.to_str() {
                Ok(path) if folders.iter().any(|d| crate::watch::contains(d, path)) => drop(found.insert(path.to_string())),
                _ => drop(others.insert(id)),
            }
        }
    }
    (found, others)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn finds_and_watches_what_is_open_for_writing() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("firdock-writers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = |n: &str| dir.join(n).to_str().unwrap().to_string();
        std::fs::write(path("read"), "x").unwrap();
        let (_read, mut log) = (std::fs::File::open(path("read")).unwrap(), std::fs::File::create(path("log")).unwrap());
        let folder = vec![dir.to_str().unwrap().to_string()];
        let mut elsewhere = Elsewhere::new();
        let found = open_for_writing(&folder, -1, &mut elsewhere);
        assert_eq!(found, HashSet::from([path("log")]));
        assert!(open_for_writing(&folder, std::process::id() as i32, &mut elsewhere).is_empty(), "the VM's own files are left out");
        assert_eq!(open_for_writing(&folder, -1, &mut elsewhere), found);
        let start = std::time::Instant::now();
        (0..10).for_each(|_| drop(open_for_writing(&folder, -1, &mut elsewhere)));
        eprintln!("a look takes {:.1} ms, {} files elsewhere", start.elapsed().as_secs_f64() * 100.0, elsewhere.len());

        let (tx, rx) = channel();
        let mut w = Writers::new(|_, _| {}, move |files| tx.send(files).unwrap());
        assert_eq!(w.watch(found.clone()), [path("log")]);
        assert!(w.watch(found).is_empty(), "it's watched already");
        for i in 0..3 {
            writeln!(log, "line {i}").unwrap();
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), [path("log")], "each write is heard of while it's open");
            std::thread::sleep(GATHER * 2);
        }
        w.watch(HashSet::new());
        while rx.recv_timeout(GATHER * 10).is_ok() {}
        writeln!(log, "more").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
