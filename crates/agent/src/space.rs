// How full Docker's disk may get, and how the Mac gets back what was deleted. The disk is a file on the Mac.
//
// That file may promise more than the Mac has left. Once a write fails that Linux has already accepted, Linux gives
// up the whole disk until the next start, and every database on it breaks off. So the Mac says how much it can still
// take, and ext4 holds back the rest: programs hear "no space left on device" in time, as on any full disk, and go on
// as soon as there's space again.
//
// Deleted files are cut out of the file on the Mac. ext4 could do that itself (`discard`), but it also does it when
// the deletion never got to the disk because a write failed: files that had just been replaced were full of zeros
// after the next start. So this does it, a piece at a time, each after a commit that worked.
use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

const DISK: &str = "/data";
const SIZE: &str = "/sys/class/block/vdb/size";
const RESERVED: &str = "/sys/fs/ext4/vdb/reserved_clusters";
const DELAYED: &str = "/sys/fs/ext4/vdb/delayed_allocation_blocks";
const COMMIT: &str = "/sys/fs/ext4/vdb/commit_late";
const BLOCK: u64 = 4096;
const FITRIM: u32 = 0xc018_5879;
const RESIZE: u32 = 0x4008_6610;
// So much has to be deleted before it's worth looking through the disk.
const WORTH_IT: u64 = 256 << 20;
const PIECE: u64 = 8 << 30;
// Smaller holes would only leave the Mac's file in pieces.
const SMALLEST: u64 = 64 << 10;

/// What ext4 holds back for itself if nobody says anything.
static USUAL: AtomicU64 = AtomicU64::new(0);
/// The size of ext4's journal, in bytes.
static JOURNAL: AtomicU64 = AtomicU64::new(0);

/// How much more the file takes on the Mac than what's in it, when nothing was left to cut out.
#[derive(Debug, PartialEq)]
enum Extra {
    Unknown,
    Cutting,
    /// All that could be is cut out, except for what was deleted since so many blocks were free.
    Cut(u64),
    Known(u64),
}

static EXTRA: Mutex<Extra> = Mutex::new(Extra::Unknown);
/// How often that was done. The Mac tells the file's size again when this changes.
pub static CUTS: AtomicU64 = AtomicU64::new(0);

fn number(file: &str) -> u64 {
    fs::read_to_string(file).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0)
}

fn look() -> Option<libc::statvfs> {
    let path = std::ffi::CString::new(DISK).ok()?;
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(path.as_ptr(), &mut s) == 0).then_some(s)
    }
}

/// Blocks to hold back when so many are free and the Mac has room for so many bytes.
fn hold_back(free: u64, room: u64, usual: u64) -> u64 {
    free.saturating_sub(room / BLOCK).max(usual)
}

/// What the Mac's room is good for. `extra` is what the file takes there beyond what's in it.
fn for_files(room: u64, journal: u64, extra: u64) -> u64 {
    // The journal takes room on the Mac as well, the first time each part of it is written. So do ext4's tables,
    // with a sixteenth of what small files take.
    room.saturating_sub(journal.saturating_sub(extra)) / 16 * 15
}

impl Extra {
    /// Whether it's worth cutting out what was deleted. `free` is how many blocks are free now, and `own` the most
    /// that ext4's tables and journal can take.
    fn is_worth_it(&mut self, extra: u64, free: u64, own: u64) -> bool {
        let least = match *self {
            Extra::Unknown => extra.min(own),
            Extra::Cutting => return false,
            Extra::Cut(before) => extra.saturating_sub(free.saturating_sub(before) * BLOCK),
            Extra::Known(least) => least.min(extra),
        };
        *self = Extra::Known(least);
        extra > least + WORTH_IT
    }
}

/// Blocks nothing has a place in. What has been written but has no place yet counts as used here, and the Mac
/// doesn't know about it.
fn free_blocks(s: &libc::statvfs) -> u64 {
    s.f_bfree as u64 + number(DELAYED)
}

/// `room` is how many bytes the Mac's disk can still take, and `taken` how many this one took there after `cuts` cuts.
pub fn keep(room: u64, taken: u64, cuts: u64) {
    let Some(s) = look() else { return };
    let (free, all) = (free_blocks(&s), s.f_blocks as u64);
    let now = number(RESERVED);
    let _ = USUAL.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
    let extra_now = taken.saturating_sub(all.saturating_sub(free) * BLOCK);
    let room = for_files(room, JOURNAL.load(Ordering::Relaxed), extra_now);
    let new = hold_back(free, room, USUAL.load(Ordering::Relaxed));
    if new != now {
        let _ = fs::write(RESERVED, new.to_string());
    }
    let own = (number(SIZE) * 512).saturating_sub(all * BLOCK);
    let mut extra = EXTRA.lock().unwrap();
    // The Mac looked at the file before the last cut was done.
    if matches!(*extra, Extra::Cut(_)) && cuts != CUTS.load(Ordering::Relaxed) {
        return;
    }
    if extra.is_worth_it(extra_now, free, own) {
        *extra = Extra::Cutting;
        std::thread::spawn(give_back);
    }
}

/// Cuts out all that was deleted, however little it is, and has the Mac look at the file again.
pub fn give_back() {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _one = ONE_AT_A_TIME.lock().unwrap();
    *EXTRA.lock().unwrap() = Extra::Cutting;
    let before = cut_out();
    *EXTRA.lock().unwrap() = before.map_or(Extra::Unknown, Extra::Cut);
    CUTS.fetch_add(1, Ordering::Relaxed);
    crate::state::changed();
}

/// Gets to know the disk, and uses all of it if `FIRDOCK_DISK_GIB` has made it larger since the last time.
pub fn begin() {
    let blocks = number(SIZE) * 512 / BLOCK;
    let mut head = [0; 1024];
    if File::open("/dev/vdb").and_then(|d| d.read_exact_at(&mut head, 1024)).is_err() {
        return;
    }
    JOURNAL.store(number_in(&head, 0x14c), Ordering::Relaxed);
    if blocks <= size_in(&head) {
        return;
    }
    let grown = File::open(DISK).map(|disk| unsafe { libc::ioctl(disk.as_raw_fd(), RESIZE as _, &blocks) });
    if !matches!(grown, Ok(0)) {
        eprintln!("agent: Docker's disk couldn't be made larger: {}", std::io::Error::last_os_error());
    }
}

fn number_in(head: &[u8; 1024], at: usize) -> u64 {
    u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]) as u64
}

/// Blocks of an ext4 file system, as its first block says.
fn size_in(head: &[u8; 1024]) -> u64 {
    number_in(head, 4) | number_in(head, 0x150) << 32
}

// Returns how many blocks were free before: all of those are cut out. Stops if the disk fails, because then what's
// deleted here may still be there after the next start.
fn cut_out() -> Option<u64> {
    let disk = File::open(DISK).ok()?;
    let before = free_blocks(&look()?);
    // ext4 counts what is deleted as free at once, but only cuts it out once that is committed.
    if unsafe { libc::syncfs(disk.as_raw_fd()) } != 0 {
        return None;
    }
    for start in (0..number(SIZE) * 512).step_by(PIECE as usize) {
        let mut piece = [start, PIECE, SMALLEST];
        if fs::write(COMMIT, "1").is_err() || unsafe { libc::ioctl(disk.as_raw_fd(), FITRIM as _, &mut piece) } != 0 {
            return None;
        }
    }
    Some(before)
}

/// After an error Linux only reads from it, until the next start.
fn is_given_up() -> bool {
    given_up(&fs::read_to_string("/proc/self/mounts").unwrap_or_default())
}

fn given_up(mounts: &str) -> bool {
    let options = mounts.lines().map(|l| l.split(' ').collect::<Vec<_>>()).find(|l| l.get(1) == Some(&DISK)).and_then(|l| l.get(3).copied());
    options.is_some_and(|o| o.split(',').any(|o| o == "ro" || o == "emergency_ro"))
}

/// Bytes that can still be saved, the size of the disk, whether it can be written, and whether it's the Mac that sets
/// the limit: "123 456 rw mac".
pub fn state() -> String {
    let (free, all) = look().map_or((0, 0), |s| (s.f_bavail as u64 * BLOCK, s.f_blocks as u64 * BLOCK));
    let limit = if number(RESERVED) > USUAL.load(Ordering::Relaxed) { "mac" } else { "own" };
    format!("{free} {all} {} {limit}", if is_given_up() { "ro" } else { "rw" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_mac_cannot_take_is_held_back() {
        assert_eq!(hold_back(1000, 5000 * BLOCK, 16), 16);
        assert_eq!(hold_back(1000, 300 * BLOCK, 16), 700);
        assert_eq!(hold_back(1000, 0, 16), 1000);
        assert_eq!(hold_back(1000, u64::MAX, 16), 16);
    }

    #[test]
    fn the_journal_needs_room_too() {
        assert_eq!(for_files(1600, 0, 0), 1500);
        assert_eq!(for_files(2600, 1000, 0), 1500);
        assert_eq!(for_files(1700, 1000, 900), 1500, "most of it has been written before");
        assert_eq!((for_files(1600, 1000, 5000), for_files(900, 1000, 0)), (1500, 0));
    }

    #[test]
    fn space_is_cut_out_when_enough_was_deleted() {
        let (mb, own) = (1 << 20, 3000 << 20);
        let blocks = |mb: u64| mb * 256;
        let mut e = Extra::Unknown;
        // A journal that is written for the first time isn't something deleted.
        assert!(!e.is_worth_it(100 * mb, 0, own) && !e.is_worth_it(300 * mb, 0, own));
        assert!(e.is_worth_it(400 * mb, 0, own));
        e = Extra::Cutting;
        assert!(!e.is_worth_it(900 * mb, 0, own) && e == Extra::Cutting);
        e = Extra::Cut(blocks(5000));
        assert!(!e.is_worth_it(350 * mb, blocks(5000), own), "what couldn't be cut out stays");
        assert!(!e.is_worth_it(200 * mb, blocks(5000), own) && e.is_worth_it(500 * mb, blocks(5300), own));
        // Something was deleted after the cut began, a lot or a little. Files may have come instead, too.
        e = Extra::Cut(blocks(5000));
        assert!(e.is_worth_it(750 * mb, blocks(5600), own) && e == Extra::Known(150 * mb));
        e = Extra::Cut(blocks(5000));
        assert!(!e.is_worth_it(250 * mb, blocks(5100), own) && e == Extra::Known(150 * mb));
        e = Extra::Cut(blocks(5000));
        assert!(!e.is_worth_it(150 * mb, blocks(4000), own) && e == Extra::Known(150 * mb));
        // More than ext4 could need: left over from another time.
        assert!(Extra::Unknown.is_worth_it(4000 * mb, 0, own));
    }

    #[test]
    fn a_disk_says_how_large_it_is() {
        let mut head = [0; 1024];
        head[4..8].copy_from_slice(&33_554_432u32.to_le_bytes());
        assert_eq!(size_in(&head) * BLOCK, 128 << 30);
        head[0x150] = 1;
        assert_eq!(size_in(&head), (1 << 32) + 33_554_432);
    }

    #[test]
    fn a_disk_that_was_given_up_is_noticed() {
        let mounts = |o: &str| format!("proc /proc proc rw 0 0\n/dev/vdb /data ext4 {o} 0 0\n/dev/vda / ext4 ro 0 0\n");
        assert!(!given_up(&mounts("rw,noatime,errors=remount-ro")));
        assert!(given_up(&mounts("rw,noatime,emergency_ro,errors=remount-ro")) && given_up(&mounts("ro,noatime")));
    }
}
