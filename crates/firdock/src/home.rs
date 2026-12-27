// What has to be right about Firdock's folder before anything can start, and what to say if it isn't.
use crate::Paths;
use std::fs::{create_dir_all, metadata, set_permissions, File, OpenOptions, Permissions};
use std::io::{Error, Write};
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

/// macOS doesn't take a longer path for a socket, neither from Firdock nor from the docker command.
const LONGEST_SOCKET: usize = 103;

/// Makes the folders everything is kept in, or says why that's impossible.
pub fn prepare(p: &Paths) -> Result<(), String> {
    let long = p.docker_sock.len().max(p.control_sock.len());
    if long > LONGEST_SOCKET {
        let most = LONGEST_SOCKET - (long - p.home.len());
        return Err(format!(
            "the path of Firdock's folder is too long. macOS allows {most} characters for it, because of the sockets in there, and it has {}: {}\n{ELSEWHERE}",
            p.home.len(),
            p.home
        ));
    }
    for d in ["image", "config", "log", "run"] {
        create_dir_all(format!("{}/{d}", p.home)).map_err(|e| unusable(p, &e))?;
    }
    let format = format_of(&p.home);
    // Mac OS Extended can't make files with holes, which Docker's disk is full of.
    if format != "apfs" {
        return Err(format!("Firdock's folder {} is on a drive formatted as {format}, which can't hold Docker's disk and sockets. It needs one formatted as APFS.\n{ELSEWHERE}", p.home));
    }
    // Sockets and disks here give full control of the VM, so they're for this user only.
    for d in [p.home.clone(), format!("{}/run", p.home)] {
        set_permissions(d, Permissions::from_mode(0o700)).map_err(|e| unusable(p, &e))?;
    }
    Ok(())
}

/// "apfs", "exfat", "smbfs"...
fn format_of(path: &str) -> String {
    let path = std::ffi::CString::new(path).unwrap_or_default();
    unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        libc::statfs(path.as_ptr(), &mut s);
        std::ffi::CStr::from_ptr(s.f_fstypename.as_ptr()).to_string_lossy().into_owned()
    }
}

/// The external drive a folder is on, if it isn't connected.
fn missing_drive(folder: &str) -> Option<&str> {
    let drive = folder.strip_prefix("/Volumes/")?.split('/').next()?;
    (!Path::new("/Volumes").join(drive).exists()).then_some(drive)
}

/// Two VMs on one disk would corrupt it, so only one daemon may run. The lock is held until it exits.
pub fn lock(p: &Paths) -> Result<File, String> {
    let mut f = OpenOptions::new().create(true).truncate(false).write(true).open(&p.lock).map_err(|e| unusable(p, &e))?;
    let begin = Instant::now();
    // A command that only looks whether a daemon runs has it for a moment.
    while f.try_lock().is_err() {
        if begin.elapsed() > Duration::from_secs(1) {
            return Err("another Firdock daemon is already running".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Who has it, for `firdock stop`.
    let _ = f.set_len(0).and_then(|_| f.write_all(std::process::id().to_string().as_bytes()));
    Ok(f)
}

pub const REINSTALL: &str = "Reinstall the app, or run scripts/build-image.sh for a development build.";

/// Whether the VM's own files are there and whole. An update or a copy that was cut short leaves them too small.
pub fn check_image(p: &Paths) -> Result<(), String> {
    for (file, size) in [(&p.kernel, kernel_size as fn(&[u8]) -> Option<u64>), (&p.rootfs, disk_size)] {
        let f = File::open(file).map_err(|_| format!("missing VM image file {file}. {REINSTALL}"))?;
        let mut head = [0; 2048];
        let least = f.read_exact_at(&mut head, 0).ok().and_then(|_| size(&head));
        if !least.is_some_and(|n| f.metadata().is_ok_and(|m| m.len() >= n)) {
            return Err(format!("the VM image file {file} is damaged. {REINSTALL}"));
        }
    }
    Ok(())
}

// Linux for arm64 doesn't say how long its file is.
fn kernel_size(head: &[u8]) -> Option<u64> {
    (head.get(56..60)? == b"ARM\x64").then_some(1 << 20)
}

fn disk_size(head: &[u8]) -> Option<u64> {
    let number = |at: usize| Some(u32::from_le_bytes(head.get(at..at + 4)?.try_into().ok()?) as u64);
    let blocks = number(1024 + 4)?;
    (head.get(1024 + 56..1024 + 58)? == [0x53, 0xef]).then_some(blocks.checked_mul(1024 << number(1024 + 24)?.min(6))?)
}

const ELSEWHERE: &str = "To use another folder, set FIRDOCK_HOME to it.";

/// Why something in the folder can't be written.
pub fn unusable(p: &Paths, e: &Error) -> String {
    if let Some(drive) = missing_drive(&p.home) {
        return format!("the drive {drive} isn't connected, and Firdock's folder {} is on it.", p.home);
    }
    let mine = unsafe { libc::getuid() };
    let m = metadata(&p.home);
    let owner = m.as_ref().map_or(mine, |m| m.uid());
    if m.is_ok_and(|m| !m.is_dir()) {
        return format!("{} is a file, and Firdock needs a folder there.\n{ELSEWHERE}", p.home);
    }
    if owner != mine {
        return format!("Firdock's folder {0} belongs to another user ({owner}), so Firdock can't use it. To make it yours: sudo chown -R {mine} '{0}'\n{ELSEWHERE}", p.home);
    }
    if e.raw_os_error() == Some(libc::ENOSPC) {
        return format!("this Mac's disk is full, so Firdock can't start. Free some space and start it again. (Its folder is {}.)", p.home);
    }
    let missing = !Path::new(&p.home).exists();
    format!("Firdock can't {} its folder {}: {}.\n{ELSEWHERE}", if missing { "make" } else { "write to" }, p.home, reason(e))
}

/// An error without Rust's "(os error 13)".
pub fn reason(e: &Error) -> String {
    let text = e.to_string();
    text.split(" (os error").next().unwrap_or(&text).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drives_are_told_apart() {
        assert_eq!(format_of("/"), "apfs");
        assert_eq!(missing_drive("/Volumes/No Such Drive/firdock"), Some("No Such Drive"));
        assert_eq!((missing_drive("/Users/me/.firdock"), missing_drive("/Volumes")), (None, None));
    }

    #[test]
    fn cut_off_files_are_noticed() {
        let mut disk = vec![0u8; 2048];
        disk[1024 + 4..1024 + 8].copy_from_slice(&1000u32.to_le_bytes());
        disk[1024 + 24] = 2;
        assert_eq!(disk_size(&disk), None, "no file system");
        disk[1024 + 56..1024 + 58].copy_from_slice(&[0x53, 0xef]);
        assert_eq!(disk_size(&disk), Some(4_096_000));
        assert_eq!((disk_size(&[]), kernel_size(&[0; 64])), (None, None));
    }
}
