// The owner that a container gave a file, stored with the file.
//
// The guest's kernel stores and reads it by itself (fs/fuse/owner.c in image/kernel/patches). It finds the files that
// have one by their sticky bit, which it gets to see anyway, so all others cost nothing. But `cp` and `ditto` copy the
// attribute without the bit, and a `chmod` on the Mac clears it. When such a change is reported, the bit is put back.
use std::ffi::{CStr, CString};

const ATTRIBUTE: &CStr = c"dev.firdock.owner";
const LONGEST: usize = 31;

/// What is stored for a file or folder with this mode: `UID:GID`, or `-` if nothing is.
pub fn of(path: &str, mode: u32) -> String {
    stored(path, mode).unwrap_or("-".into())
}

fn stored(path: &str, mode: u32) -> Option<String> {
    let file = CString::new(path).ok()?;
    let mut value = [0u8; LONGEST];
    let n = unsafe { libc::getxattr(file.as_ptr(), ATTRIBUTE.as_ptr(), value.as_mut_ptr().cast(), LONGEST, 0, libc::XATTR_NOFOLLOW) };
    let owner = std::str::from_utf8(&value[..usize::try_from(n).ok()?]).ok()?;
    if owner.is_empty() || !owner.bytes().all(|b| b.is_ascii_digit() || b":t".contains(&b)) {
        return None;
    }
    let sticky = libc::S_ISVTX as u32;
    if mode & sticky == 0 {
        // Where that isn't allowed, or the disk knows no such bit, the guest just won't find it.
        unsafe { libc::fchmodat(libc::AT_FDCWD, file.as_ptr(), (mode & 0o7777 | sticky) as libc::mode_t, libc::AT_SYMLINK_NOFOLLOW) };
    }
    Some(owner.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn a_copy_keeps_its_owner() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("firdock-owner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = |n: &str| dir.join(n).to_str().unwrap().to_string();
        let mode = |n: &str| std::fs::symlink_metadata(path(n)).unwrap().mode();
        std::fs::write(path("a"), "x").unwrap();
        std::fs::set_permissions(path("a"), PermissionsExt::from_mode(0o640)).unwrap();
        assert_eq!(of(&path("a"), mode("a")), "-");
        assert_eq!(mode("a") & 0o7777, 0o640, "a file nobody gave an owner is left alone");
        let set = |n: &str, v: &str| {
            let file = CString::new(path(n)).unwrap();
            assert_eq!(unsafe { libc::setxattr(file.as_ptr(), ATTRIBUTE.as_ptr(), v.as_ptr().cast(), v.len(), 0, 0) }, 0);
        };
        // As `cp` leaves a copy: with the attribute, but without the bit.
        set("a", "999:998");
        assert_eq!(of(&path("a"), mode("a")), "999:998");
        assert_eq!(mode("a") & 0o7777, 0o1640);
        for bad in ["", "1 2:3", "root:root", "9999999999999999999999999999999:1"] {
            set("a", bad);
            assert_eq!(of(&path("a"), mode("a")), "-", "{bad}");
        }
        assert_eq!(of(&path("gone"), 0o100644), "-");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
