// Keeps what Rosetta has translated. Without this it translates every x86 program anew each time it starts.
//
// Apple's own daemon for that (`rosettad`) keeps a program waiting until all of it is translated, which takes
// seconds for a big one, and reads the whole file at every start to recognize it. So Rosetta finds this at the
// daemon's address instead, which macOS tells it (crates/firdock/src/vm.rs) and which the kernel lets every
// container reach (image/kernel/patches/24). It says at once what's there already. If nothing is, Rosetta
// starts the program as it would without a cache, and what's used again gets translated in the background.
use crate::emulators::ROSETTA;
use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{fchown, symlink, DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::process::Command;
use tokio::sync::{mpsc, Semaphore};
use tokio::time::timeout;

const ADDRESS: &[u8] = b"\0firdock-rosetta";
const TRANSLATOR: &str = "/mnt/rosetta/rosettad";
const CACHE: &str = "/data/firdock/rosetta";
// The translations again, where nobody can write. A program is given the file its own is in, and could
// otherwise change it for all others.
const SHOWN: &str = "/run/firdock/rosetta";
/// All that the translator sees of the VM: itself, and /proc for what it's given.
const CELL: &str = "/run/firdock/translator";
const MAX_CLIENTS: usize = 256;
const PATIENCE: Duration = Duration::from_secs(5);
const MAX_WAITING: usize = 256;
/// What the translations may take on the disk, and what's kept of them when they did.
const FULL: u64 = 1 << 30;
const TRIMMED: u64 = FULL / 4 * 3;
const DAY: Duration = Duration::from_secs(24 * 3600);
const MONTH: Duration = Duration::from_secs(30 * 24 * 3600);
/// Runs the translator. No container has a user with this number.
const USER: u32 = 15_000_000;
/// The translator needs 24 to 31 bytes of memory for each byte of code, and a few more to start with.
const MEMORY: u64 = 32;
const LITTLE: u64 = 256 << 20;
/// macOS never gets back what the VM has once used, so a big program has to be worth that.
const OFTEN: u32 = 5;
// Links in `files` lead from a file's identity to the digest its translation is named by. If there's none, they
// say how often the file has been used, or that it can't be translated.
const USED: &str = "used-";
const NEVER: &str = "no-translation";

type Digest = [u8; 32];

fn hex(d: &Digest) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Digest> {
    let mut d = [0; 32];
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    for (i, b) in d.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(d)
}

/// The same for all containers of an image, because they share its files, until someone changes the file.
fn identity(m: &Metadata) -> String {
    format!("{:x}-{:x}-{:x}.{:x}-{:x}.{:x}", m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec())
}

/// Whether the VM itself has mounted the file system: Docker for a container, or its own disk. One that a
/// container brings could pass a file off as another, whose translation all others then get. And what the VM
/// knows about a file in a Mac folder can be older than the file.
fn believable(mountinfo: &str, dev: u64) -> bool {
    let dev = format!("{}:{}", libc::major(dev), libc::minor(dev));
    let ours = |kind: &str| ["overlay ", "ext4 "].iter().any(|k| kind.starts_with(k));
    mountinfo.lines().any(|l| l.split(' ').nth(2) == Some(&dev) && l.split_once(" - ").is_some_and(|(_, kind)| ours(kind)))
}

/// The memory it takes to translate a program. None if it isn't one for x86-64.
fn memory_needed(f: &File) -> Option<u64> {
    let mut head = [0; 64];
    f.read_exact_at(&mut head, 0).ok()?;
    let number = |b: &[u8], at: usize, len: usize| b[at..at + len].iter().rev().fold(0, |n, b| n << 8 | u64::from(*b));
    let (at, size, count) = (number(&head, 32, 8), number(&head, 54, 2) as usize, number(&head, 56, 2) as usize);
    if !head.starts_with(b"\x7fELF\x02\x01") || number(&head, 18, 2) != 62 || size < 56 || count > 512 {
        return None;
    }
    let mut parts = vec![0; size * count];
    f.read_exact_at(&mut parts, at).ok()?;
    // Those that are loaded, and may be run.
    let code = parts.chunks(size).filter(|p| number(p, 0, 4) == 1 && number(p, 4, 4) & 1 == 1).map(|p| number(p, 32, 8).min(1 << 40));
    Some((16 << 20) + code.sum::<u64>() * MEMORY)
}

/// All the memory the VM can have.
fn all_memory() -> u64 {
    let mut s: libc::sysinfo = unsafe { std::mem::zeroed() };
    unsafe { libc::sysinfo(&mut s) };
    s.totalram as u64 * u64::from(s.mem_unit)
}

/// Whether to translate a program now that it's used again. `spare` is what the VM has without growing.
fn worth_it(uses: u32, need: u64, spare: impl Fn() -> u64, all: u64) -> bool {
    need <= LITTLE || need <= spare() || (uses >= OFTEN && need <= all / 2)
}

/// Who may only run a program, but not read it, mustn't get to read its translation either.
fn may_be_read(f: &File) -> bool {
    let flags = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETFL) };
    flags >= 0 && flags & libc::O_PATH == 0 && flags & libc::O_ACCMODE != libc::O_WRONLY
}

enum Found {
    Translation(Digest, File),
    Never,
    Used(u32),
}

struct Cache {
    files: PathBuf,
    translations: PathBuf,
    shown: PathBuf,
}

impl Cache {
    fn at(dir: &str, shown: &str) -> Cache {
        let sub = |name| Path::new(dir).join(name);
        Cache { files: sub("files"), translations: sub("translations"), shown: shown.into() }
    }

    fn find(&self, id: &str) -> Found {
        let Ok(to) = fs::read_link(self.files.join(id)) else { return Found::Used(0) };
        let to = to.to_string_lossy();
        if to == NEVER {
            return Found::Never;
        }
        match unhex(&to).and_then(|d| Some((d, File::open(self.shown.join(&*to)).ok()?))) {
            Some((digest, f)) => Found::Translation(digest, f),
            // Its translation has been thrown away if this isn't a number.
            None => Found::Used(to.strip_prefix(USED).and_then(|n| n.parse().ok()).unwrap_or(1)),
        }
    }

    fn remember(&self, id: &str, what: &str) -> Result<()> {
        let new = self.files.join(format!("{id}.new"));
        let _ = fs::remove_file(&new);
        symlink(what, &new)?;
        fs::rename(new, self.files.join(id))
    }

    /// Takes over what the translator has written. Returns its size.
    fn keep(&self, new: &Path, f: &File, digest: &str) -> Result<u64> {
        let size = f.metadata()?.len();
        if size == 0 {
            return Err(ErrorKind::InvalidData.into());
        }
        fchown(f, Some(0), Some(0))?;
        f.set_permissions(Permissions::from_mode(0o444))?;
        // A power cut must not leave half a translation behind.
        f.sync_all()?;
        fs::rename(new, self.translations.join(digest))?;
        Ok(size)
    }

    /// Forgets what hasn't been used for long, and more of it when the disk space is used up. Returns how much of
    /// that the rest takes.
    fn trim(&self, full: u64, trimmed: u64) -> u64 {
        let now = SystemTime::now();
        let list = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| Some((e.path(), fs::symlink_metadata(e.path()).ok()?)));
        let old = |t: SystemTime| now.duration_since(t).is_ok_and(|age| age > MONTH);
        for (link, _) in list(&self.files).filter(|(_, m)| m.modified().is_ok_and(old)) {
            let _ = fs::remove_file(link);
        }
        let mut all: Vec<_> = list(&self.translations).filter_map(|(p, m)| Some((m.modified().ok()?, m.len(), p))).collect();
        all.sort();
        let mut total: u64 = all.iter().map(|(_, size, _)| size).sum();
        let goal = if total > full { trimmed } else { full };
        for (used, size, path) in all {
            if total <= goal && !old(used) {
                break;
            }
            let _ = fs::remove_file(path);
            total -= size;
        }
        total
    }
}

// Translations are made by one version of Rosetta for one kind of processor.
fn made_for() -> Result<String> {
    let version = |path: &str| fs::metadata(path).map(|m| format!("{path} {} {}\n", m.len(), m.mtime()));
    let processors = fs::read_to_string("/proc/cpuinfo")?;
    Ok(version(ROSETTA)? + &version(TRANSLATOR)? + processors.split("\n\n").next().unwrap_or_default())
}

fn mount(from: &str, to: &str, kind: &CStr, flags: libc::c_ulong, options: &CStr) -> Result<()> {
    let c = |s: &str| CString::new(s).map_err(Error::other);
    match unsafe { libc::mount(c(from)?.as_ptr(), c(to)?.as_ptr(), kind.as_ptr(), flags, options.as_ptr().cast()) } {
        0 => Ok(()),
        _ => Err(Error::last_os_error()),
    }
}

fn open_cache() -> Result<Cache> {
    let cache = Cache::at(CACHE, SHOWN);
    let (note, made_for) = (format!("{CACHE}/made-for"), made_for()?);
    if fs::read_to_string(&note).ok().as_ref() != Some(&made_for) {
        match fs::remove_dir_all(CACHE) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        for dir in [Path::new(CACHE), &cache.files, &cache.translations] {
            DirBuilder::new().mode(0o700).create(dir)?;
        }
        fs::write(note, made_for)?;
    }
    let safe = libc::MS_NOSUID | libc::MS_NODEV;
    fs::create_dir_all(SHOWN)?;
    mount(&cache.translations.to_string_lossy(), SHOWN, c"", libc::MS_BIND, c"")?;
    mount("", SHOWN, c"", libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | safe, c"")?;
    let (program, proc) = (format!("{CELL}/rosettad"), format!("{CELL}/proc"));
    fs::create_dir_all(&proc)?;
    File::create(&program)?;
    mount(TRANSLATOR, &program, c"", libc::MS_BIND, c"")?;
    mount("proc", &proc, c"proc", libc::MS_NOEXEC | safe, c"subset=pid,hidepid=invisible")?;
    Ok(cache)
}

fn digest(f: &File) -> Result<Digest> {
    let mut sum = ring::digest::Context::new(&ring::digest::SHA256);
    let (mut buf, mut at) = (vec![0; 256 * 1024], 0);
    loop {
        // The program that sent the file has the same place in it.
        let n = f.read_at(&mut buf, at)?;
        if n == 0 {
            return sum.finish().as_ref().try_into().map_err(Error::other);
        }
        sum.update(&buf[..n]);
        at += n as u64;
    }
}

/// The translator that's running. 0 if there's none, and -1 once the VM shuts down.
static RUNNING: AtomicI32 = AtomicI32::new(0);

/// The disk can't be closed while someone writes to it.
pub fn stop() {
    let pid = RUNNING.swap(-1, Ordering::SeqCst);
    if pid > 0 {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

/// Runs Apple's translator. It reads whatever a container hands it. Should one take it over that way, there's
/// nothing it can reach but this file and its own translation: no other files, no network, no second process.
async fn run_translator(f: &File, need: u64, to: &File) -> Result<()> {
    let mut c = Command::new("/rosettad");
    c.args(["translate", "/proc/self/fd/0", "/proc/self/fd/1"]).env_clear();
    c.stdin(f.try_clone()?).stdout(to.try_clone()?).stderr(Stdio::null()).kill_on_drop(true);
    let cell = CString::new(CELL)?;
    unsafe {
        c.pre_exec(move || {
            let limit = |what, n| libc::setrlimit(what, &libc::rlimit { rlim_cur: n, rlim_max: n });
            // It's the first to go when memory runs out.
            fs::write("/proc/self/oom_score_adj", "1000")?;
            let ok = libc::setpriority(libc::PRIO_PROCESS as _, 0, 10) == 0
                && libc::unshare(libc::CLONE_NEWNET | libc::CLONE_NEWIPC) == 0
                && limit(libc::RLIMIT_AS, need + need / 4) == 0
                && limit(libc::RLIMIT_FSIZE, FULL / 2) == 0
                && limit(libc::RLIMIT_CPU, 120) == 0
                && limit(libc::RLIMIT_CORE, 0) == 0
                && limit(libc::RLIMIT_NPROC, 1) == 0
                && libc::chroot(cell.as_ptr()) == 0
                && libc::chdir(c"/".as_ptr()) == 0
                && libc::setgroups(0, std::ptr::null()) == 0
                && libc::setgid(USER) == 0
                && libc::setuid(USER) == 0
                && libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0;
            if ok { Ok(()) } else { Err(Error::last_os_error()) }
        });
    }
    let mut child = c.spawn()?;
    let pid = child.id().unwrap_or(0) as i32;
    if RUNNING.compare_exchange(0, pid, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        // The VM shuts down, and dropping the child ends it.
        return Err(ErrorKind::Interrupted.into());
    }
    let status = child.wait().await?;
    let _ = RUNNING.compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst);
    if status.success() { Ok(()) } else { Err(Error::other(status.to_string())) }
}

/// The name of a file's translation, which is made if there's none, and how much disk space that took.
async fn translate(cache: &Cache, f: &Arc<File>, need: u64) -> Result<(String, u64)> {
    let same = f.clone();
    let digest = hex(&tokio::task::spawn_blocking(move || digest(&same)).await??);
    if cache.translations.join(&digest).exists() {
        return Ok((digest, 0));
    }
    let new = cache.translations.join("new");
    let _ = fs::remove_file(&new);
    let to = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&new)?;
    fchown(&to, Some(USER), Some(USER))?;
    let made = run_translator(f, need, &to).await.and_then(|_| cache.keep(&new, &to, &digest));
    let _ = fs::remove_file(&new);
    Ok((digest, made?))
}

struct Job {
    id: String,
    file: File,
    need: u64,
}

struct Server {
    cache: Cache,
    waiting: Mutex<HashSet<String>>,
    queue: mpsc::Sender<Job>,
}

impl Server {
    async fn translate_all(&self, mut queue: mpsc::Receiver<Job>) {
        let mut total = FULL + 1;
        while let Some(Job { id, file, need }) = queue.recv().await {
            if total > FULL {
                total = self.cache.trim(FULL, TRIMMED);
            }
            let f = Arc::new(file);
            let made = translate(&self.cache, &f, need).await;
            if RUNNING.load(Ordering::SeqCst) < 0 {
                return;
            }
            // Someone may have changed the file meanwhile.
            if f.metadata().is_ok_and(|m| identity(&m) == id) {
                let _ = self.cache.remember(&id, made.as_ref().map_or(NEVER, |(digest, _)| digest));
            }
            total += made.map_or(0, |(_, size)| size);
            self.waiting.lock().unwrap().remove(&id);
        }
    }

    /// The program has been told already that there's no translation, and starts.
    fn missed(&self, id: String, file: File, uses: u32) {
        let Some(need) = memory_needed(&file) else {
            let _ = self.cache.remember(&id, NEVER);
            return;
        };
        if uses == 0 || !worth_it(uses, need, || crate::available().unwrap_or(0) << 10, all_memory()) {
            let _ = self.cache.remember(&id, &format!("{USED}{}", uses.saturating_add(1)));
            return;
        }
        let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        if file.metadata().is_ok_and(|m| believable(&mounts, m.dev())) && self.waiting.lock().unwrap().insert(id.clone()) {
            if let Err(e) = self.queue.try_send(Job { id, file, need }) {
                self.waiting.lock().unwrap().remove(&e.into_inner().id);
            }
        }
    }

    async fn answer(&self, client: Client) -> Result<()> {
        // It asks whether it's welcome before it says what it wants. This saves it that wait.
        client.say(&[1], None)?;
        if client.hear().await?.0 != b"?" || client.hear().await?.0 != b"t" {
            return Ok(());
        }
        let (_, Some(f)) = client.hear().await? else { return Ok(()) };
        let m = f.metadata()?;
        let id = identity(&m);
        match if m.is_file() && may_be_read(&f) { self.cache.find(&id) } else { Found::Never } {
            Found::Translation(digest, translation) => {
                client.say(&[1], None)?;
                client.say(&digest, None)?;
                client.say(&[0], Some(&translation))?;
                // Those that weren't used for longest go first when the disk space is used up.
                if translation.metadata()?.modified()?.elapsed().is_ok_and(|age| age > DAY) {
                    File::open(self.cache.translations.join(hex(&digest)))?.set_modified(SystemTime::now())?;
                }
            }
            Found::Used(uses) => {
                client.say(&[0], None)?;
                self.missed(id, f, uses);
            }
            Found::Never => client.say(&[0], None)?,
        }
        Ok(())
    }
}

/// A socket on which every message arrives as one piece, maybe with a file.
type Socket = AsyncFd<OwnedFd>;

fn readable(s: OwnedFd) -> Result<Socket> {
    // It owns the descriptor, which stays what it is.
    Ok(unsafe { AsyncFd::register_with_interest(s, Interest::READABLE) }?)
}

struct Client(Socket);

impl Client {
    async fn hear(&self) -> Result<(Vec<u8>, Option<File>)> {
        self.0.async_io(Interest::READABLE, |s| receive(s.as_raw_fd())).await
    }

    fn say(&self, data: &[u8], file: Option<&File>) -> Result<()> {
        send(self.0.as_raw_fd(), data, file)
    }
}

fn receive(socket: RawFd) -> Result<(Vec<u8>, Option<File>)> {
    let mut data = [0u8; 64];
    let mut control = [0u64; 3];
    unsafe {
        let mut part = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: data.len() };
        let mut msg: libc::msghdr = std::mem::zeroed();
        (msg.msg_iov, msg.msg_iovlen) = (&mut part, 1);
        // Room for one file. The kernel closes any others.
        (msg.msg_control, msg.msg_controllen) = (control.as_mut_ptr().cast(), libc::CMSG_LEN(4) as _);
        let n = libc::recvmsg(socket, &mut msg, libc::MSG_CMSG_CLOEXEC);
        if n < 0 {
            return Err(Error::last_os_error());
        }
        let c = libc::CMSG_FIRSTHDR(&msg);
        let file = !c.is_null() && (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS;
        Ok((data[..n as usize].to_vec(), file.then(|| File::from_raw_fd(libc::CMSG_DATA(c).cast::<RawFd>().read_unaligned()))))
    }
}

fn send(socket: RawFd, data: &[u8], file: Option<&File>) -> Result<()> {
    let mut control = [0u64; 3];
    let sent = unsafe {
        let mut part = libc::iovec { iov_base: data.as_ptr().cast_mut().cast(), iov_len: data.len() };
        let mut msg: libc::msghdr = std::mem::zeroed();
        (msg.msg_iov, msg.msg_iovlen) = (&mut part, 1);
        if let Some(f) = file {
            (msg.msg_control, msg.msg_controllen) = (control.as_mut_ptr().cast(), libc::CMSG_LEN(4) as _);
            let c = libc::CMSG_FIRSTHDR(&msg);
            ((*c).cmsg_level, (*c).cmsg_type, (*c).cmsg_len) = (libc::SOL_SOCKET, libc::SCM_RIGHTS, libc::CMSG_LEN(4) as _);
            libc::CMSG_DATA(c).cast::<RawFd>().write_unaligned(f.as_raw_fd());
        }
        libc::sendmsg(socket, &msg, libc::MSG_NOSIGNAL)
    };
    if sent < 0 { Err(Error::last_os_error()) } else { Ok(()) }
}

fn listen() -> Result<Socket> {
    unsafe {
        let s = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0);
        if s < 0 {
            return Err(Error::last_os_error());
        }
        let s = OwnedFd::from_raw_fd(s);
        // Rosetta uses the whole length for the name, with zeros at its end.
        let mut address: libc::sockaddr_un = std::mem::zeroed();
        address.sun_family = libc::AF_UNIX as _;
        std::ptr::copy_nonoverlapping(ADDRESS.as_ptr(), address.sun_path.as_mut_ptr().cast(), ADDRESS.len());
        let size = std::mem::size_of_val(&address) as _;
        if libc::bind(s.as_raw_fd(), (&raw const address).cast(), size) != 0 || libc::listen(s.as_raw_fd(), 1024) != 0 {
            return Err(Error::last_os_error());
        }
        readable(s)
    }
}

fn accept(s: &OwnedFd) -> Result<OwnedFd> {
    match unsafe { libc::accept4(s.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC) } {
        fd if fd >= 0 => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
        _ => Err(Error::last_os_error()),
    }
}

async fn serve(clients: Socket) {
    let mut server: Option<Arc<Server>> = None;
    let limit = Arc::new(Semaphore::new(MAX_CLIENTS));
    loop {
        // Whoever is turned away goes on without a translation.
        let Ok(client) = clients.async_io(Interest::READABLE, accept).await.and_then(readable) else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Ok(permit) = limit.clone().try_acquire_owned() else { continue };
        if server.is_none() {
            let cache = match open_cache() {
                Ok(c) => c,
                Err(e) => return eprintln!("agent: x86 programs are translated anew each time: {e}"),
            };
            let (queue, waiting) = mpsc::channel(MAX_WAITING);
            let new = Arc::new(Server { cache, waiting: Default::default(), queue });
            let translator = new.clone();
            tokio::spawn(async move { translator.translate_all(waiting).await });
            server = Some(new);
        }
        let Some(server) = server.clone() else { return };
        tokio::spawn(async move {
            let _ = timeout(PATIENCE, server.answer(Client(client))).await;
            drop(permit);
        });
    }
}

pub fn start() {
    if !Path::new(TRANSLATOR).exists() {
        return;
    }
    match listen() {
        Ok(l) => drop(tokio::spawn(serve(l))),
        Err(e) => eprintln!("agent: x86 programs are translated anew each time: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(name: &str) -> Cache {
        let dir = std::env::temp_dir().join(format!("firdock-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let c = Cache::at(&dir.to_string_lossy(), &dir.join("translations").to_string_lossy());
        for d in [&c.files, &c.translations] {
            fs::create_dir_all(d).unwrap();
        }
        c
    }

    fn write(path: PathBuf, text: &str, days_old: u32) -> PathBuf {
        fs::write(&path, text).unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(SystemTime::now() - DAY * days_old).unwrap();
        path
    }

    #[test]
    fn the_cache_knows_what_it_has() {
        let c = cache("find");
        assert!(matches!(c.find("a"), Found::Used(0)));
        c.remember("a", "used-3").unwrap();
        assert!(matches!(c.find("a"), Found::Used(3)));
        let name = "0f".repeat(32);
        c.remember("a", &name).unwrap();
        assert!(matches!(c.find("a"), Found::Used(1)), "its translation was thrown away");
        write(c.translations.join(&name), "code", 0);
        let Found::Translation(d, f) = c.find("a") else { panic!() };
        assert_eq!((d, hex(&d), std::io::read_to_string(f).unwrap()), ([15; 32], name, "code".into()));
        c.remember("a", NEVER).unwrap();
        assert!(matches!(c.find("a"), Found::Never));
        assert_eq!((unhex("0g"), unhex(&"0g".repeat(32)), unhex(&"\u{e9}".repeat(32))), (None, None, None));
    }

    #[test]
    fn a_big_program_must_be_worth_its_memory() {
        let (mb, gb) = (1 << 20, 1 << 30);
        assert!(worth_it(1, 100 * mb, || 0, 3 * gb));
        assert!(worth_it(1, gb, || 2 * gb, 8 * gb), "the VM has it already");
        assert!(!worth_it(4, gb, || 100 * mb, 8 * gb) && worth_it(5, gb, || 100 * mb, 8 * gb));
        assert!(!worth_it(500, 5 * gb, || gb, 8 * gb));
    }

    #[test]
    fn code_is_counted() {
        let part = |kind: u8, flags: u8, size: u8| [vec![kind, 0, 0, 0, flags, 0, 0, 0], vec![0; 24], vec![size, 1, 0, 0, 0, 0, 0, 0], vec![0; 16]].concat();
        let program = |machine: u8| {
            let mut b = [b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x03\0".to_vec(), vec![machine], vec![0; 45]].concat();
            (b[32], b[54], b[56]) = (64, 56, 4);
            [b, part(1, 5, 1), part(1, 6, 7), part(4, 5, 9), part(1, 1, 2)].concat()
        };
        let c = cache("code");
        let need = |bytes: &[u8]| {
            fs::write(c.files.join("x"), bytes).unwrap();
            memory_needed(&File::open(c.files.join("x")).unwrap())
        };
        assert_eq!(need(&program(62)), Some((16 << 20) + (257 + 258) * 32));
        assert_eq!((need(&program(183)), need(b"#!/bin/sh"), need(&program(62)[..100])), (None, None, None));
    }

    #[test]
    fn a_translation_is_kept_and_nobody_can_write_to_it() {
        let c = cache("keep");
        let new = write(c.translations.join("new"), "", 0);
        assert!(c.keep(&new, &File::open(&new).unwrap(), "d").is_err(), "nothing was written");
        write(new.clone(), "code", 0);
        assert_eq!(c.keep(&new, &File::open(&new).unwrap(), "d").unwrap(), 4);
        assert_eq!(fs::metadata(c.translations.join("d")).unwrap().mode() & 0o777, 0o444);
        assert!(!new.exists());
    }

    #[test]
    fn only_the_vms_own_file_systems_are_believed() {
        let mountinfo = "66 1 254:16 / /data rw,noatime - ext4 /dev/vdb rw\n\
            70 1 0:42 / /mnt/mac rw,relatime - virtiofs mac rw\n\
            71 1 0:43 / /mnt/rosetta rw,relatime - virtiofs rosetta rw\n\
            90 1 0:57 / /run/docker/x/rootfs rw,relatime shared:9 - overlay overlay rw,lowerdir=/x\n\
            91 1 0:58 / /run/y rw,relatime - tmpfs overlay rw\n";
        let known = |major, minor| believable(mountinfo, libc::makedev(major, minor));
        assert!(known(254, 16) && known(0, 57));
        assert!(!known(0, 42) && !known(0, 43) && !known(0, 58) && !known(0, 5) && !known(0, 99) && !known(254, 1));
    }

    #[test]
    fn a_program_that_can_only_be_run_stays_unread() {
        let open = |flags| unsafe { File::from_raw_fd(libc::open(c"/proc/self/exe".as_ptr(), flags)) };
        assert!(may_be_read(&open(libc::O_RDONLY)) && !may_be_read(&open(libc::O_PATH)));
        let path = write(cache("read").files.join("x"), "x", 0);
        assert!(!may_be_read(&OpenOptions::new().write(true).open(path).unwrap()));
    }

    #[test]
    fn the_oldest_make_room() {
        let c = cache("trim");
        let there = |c: &Cache| ["a", "b", "c", "d"].into_iter().filter(|n| c.translations.join(n).exists()).collect::<String>();
        for (name, days) in [("a", 31), ("b", 3), ("c", 2), ("d", 1)] {
            write(c.translations.join(name), "0123456789", days);
        }
        assert_eq!((c.trim(100, 20), there(&c)), (30, "bcd".into()), "unused for a month");
        assert_eq!((c.trim(29, 20), there(&c)), (20, "cd".into()));
        assert_eq!((c.trim(20, 0), there(&c)), (20, "cd".into()));
    }

    #[test]
    fn files_and_messages_arrive_whole() {
        let mut pair = [0; 2];
        assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, pair.as_mut_ptr()) }, 0);
        let [a, b] = pair.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
        send(a.as_raw_fd(), b"?", None).unwrap();
        send(a.as_raw_fd(), &[1], Some(&File::open("/proc/self/comm").unwrap())).unwrap();
        drop(a);
        let (said, f) = receive(b.as_raw_fd()).unwrap();
        assert!(said == b"?" && f.is_none());
        let (said, f) = receive(b.as_raw_fd()).unwrap();
        assert_eq!((said, std::io::read_to_string(f.unwrap()).unwrap()), (vec![1], fs::read_to_string("/proc/self/comm").unwrap()));
        let (said, f) = receive(b.as_raw_fd()).unwrap();
        assert!(said.is_empty() && f.is_none(), "the other end is closed");
    }
}
