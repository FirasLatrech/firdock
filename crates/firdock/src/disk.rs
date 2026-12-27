// The VM's data disk is a file on the Mac that grows with what's in it.
use crate::home::reason;
use std::ffi::CString;
use std::fs::{metadata, remove_file, set_permissions, OpenOptions, Permissions};
use std::io::{Error, ErrorKind};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

const GIB: u64 = 1 << 30;
// macOS needs some room of its own: when it can't write its swap files any more, programs get killed.
const FOR_THE_MAC: u64 = 2 * GIB;

/// Makes the disk if there's none, or a larger one if `FIRDOCK_DISK_GIB` says so now. Returns whether it has never
/// been written, so the guest may format it.
pub fn prepare(path: &str, gib: Option<u64>, usual: u64) -> Result<bool, String> {
    let failed = |e: Error| match e.raw_os_error() {
        Some(libc::ENOSPC) => format!("this Mac's disk is too full for Docker's disk {path}. Free some space and start it again."),
        Some(libc::EFBIG | libc::EINVAL) => format!("the drive can't hold a file as large as Docker's disk {path}. Use a folder on an APFS drive, or a smaller disk: FIRDOCK_DISK_GIB=3 firdock start"),
        _ => format!("can't use Docker's disk {path}: {}", reason(&e)),
    };
    let new = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path);
    let f = match new {
        Err(e) if e.kind() == ErrorKind::AlreadyExists => OpenOptions::new().write(true).open(path),
        new => new,
    }
    .map_err(failed)?;
    let now = f.metadata().map_err(failed)?.len();
    // Without a size, the first start ended while it made the file.
    let size = if now == 0 { Some(gib.unwrap_or(usual)) } else { gib }.map(|g| g * GIB);
    if let Some(size) = size.filter(|s| *s > now) {
        if let Err(e) = f.set_len(size) {
            if now == 0 {
                let _ = remove_file(path);
            }
            return Err(failed(e));
        }
    }
    set_permissions(path, Permissions::from_mode(0o600)).map_err(failed)?;
    Ok(metadata(path).map_err(failed)?.blocks() == 0)
}

/// Set for a daemon that repairs the disk before it starts Linux on it.
pub const REPAIR: &str = "FIRDOCK_REPAIR";

/// Keeps the disk as it is, before a repair changes it. On APFS that takes no time and no space.
pub fn keep_copy(path: &str) -> Result<String, String> {
    // One from an earlier repair stays: it may be the only one that nobody has touched.
    let names = std::iter::once(format!("{path}.before-repair")).chain((2..).map(|n| format!("{path}.before-repair-{n}")));
    let copy = names.into_iter().find(|c| std::fs::symlink_metadata(c).is_err()).unwrap_or_default();
    let (from, to) = (CString::new(path), CString::new(copy.clone()));
    let done = matches!((from, to), (Ok(from), Ok(to)) if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) } == 0);
    done.then_some(copy).ok_or_else(|| format!("can't keep a copy of Docker's disk {path}, so it stays as it is: {}", reason(&Error::last_os_error())))
}

pub struct Room {
    /// How much the disk may still grow.
    pub grow: u64,
    /// What the Mac has left. Not all of it is for Docker.
    pub left: u64,
    /// What the disk takes now.
    pub taken: u64,
}

pub fn room(path: &str) -> Option<Room> {
    let taken = metadata(path).ok()?.blocks() * 512;
    let path = CString::new(path).ok()?;
    let s = unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        (libc::statfs(path.as_ptr(), &mut s) == 0).then_some(s)?
    };
    let unit = s.f_bsize as u64;
    let (left, all) = (s.f_bavail * unit, s.f_blocks * unit);
    Some(Room { grow: left.saturating_sub(FOR_THE_MAC.min(all / 20)), left, taken })
}

/// "1.9 GB", as the Finder counts.
pub fn size(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    match gb {
        _ if gb < 1.0 => format!("{:.0} MB", gb * 1000.0),
        _ if gb < 100.0 => format!("{gb:.1} GB"),
        _ => format!("{gb:.0} GB"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_is_made_once_and_only_grows() {
        let path = std::env::temp_dir().join(format!("firdock-disk-{}", std::process::id())).display().to_string();
        let len = || metadata(&path).unwrap().len() / GIB;
        // What a first start leaves behind that ended too early.
        std::fs::write(&path, "").unwrap();
        assert_eq!((prepare(&path, None, 8), len()), (Ok(true), 8));
        assert_eq!((prepare(&path, None, 128), len()), (Ok(true), 8), "nothing says it should grow");
        std::os::unix::fs::FileExt::write_all_at(&OpenOptions::new().write(true).open(&path).unwrap(), b"data", 0).unwrap();
        assert_eq!((prepare(&path, Some(16), 128), len()), (Ok(false), 16));
        assert_eq!((prepare(&path, Some(8), 128), len()), (Ok(false), 16), "it never shrinks");
        let copy = keep_copy(&path).unwrap();
        assert!(std::fs::File::open(&copy).is_ok_and(|f| f.metadata().is_ok_and(|m| m.len() == 16 * GIB)));
        remove_file(copy).unwrap();
        assert!(room(&path).is_some_and(|r| r.grow < r.left && r.taken > 0 && r.taken < GIB));
        remove_file(&path).unwrap();
        assert!(prepare("/nowhere/data.img", None, 8).unwrap_err().contains("No such file"));
    }

    #[test]
    fn sizes_are_short() {
        assert_eq!([size(0), size(950_000_000), size(1_940_000_000), size(137_438_953_472)], ["0 MB", "950 MB", "1.9 GB", "137 GB"]);
    }
}
