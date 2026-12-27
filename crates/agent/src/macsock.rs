// Tools on the Mac that let a container use Docker mount the socket by its path on the Mac, which is what
// DOCKER_HOST says: Testcontainers, act and many others. The VM has that path too, but macOS lets nobody here
// use one of its sockets, or even look at it. So the socket's folder, which has nothing else for the VM, is
// covered by one that has Docker's socket as it is here, under the same name.
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Where the Mac says its socket is (crates/firdock/src/vm.rs).
fn path(cmdline: &str) -> Option<String> {
    let path = crate::state::unescape(cmdline.split_whitespace().find_map(|w| w.strip_prefix("firdock.sock="))?);
    path.starts_with('/').then_some(path)
}

fn mount(what: &str, at: &Path, kind: &str, flags: libc::c_ulong, options: &str) -> Result<()> {
    let c = |s: &[u8]| std::ffi::CString::new(s).map_err(Error::other);
    let (what, at, kind, options) = (c(what.as_bytes())?, c(at.as_os_str().as_bytes())?, c(kind.as_bytes())?, c(options.as_bytes())?);
    match unsafe { libc::mount(what.as_ptr(), at.as_ptr(), kind.as_ptr(), flags, options.as_ptr().cast()) } {
        0 => Ok(()),
        _ => Err(Error::last_os_error()),
    }
}

/// Puts `sock` there.
pub fn cover(sock: &str) -> Result<()> {
    let Some(mac) = path(&std::fs::read_to_string("/proc/cmdline")?) else { return Ok(()) };
    let mac = Path::new(&mac);
    match mount("tmpfs", mac.parent().unwrap_or(mac), "tmpfs", libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, "size=64k,mode=755") {
        // A folder that isn't shared with the VM. Then nobody can name it either.
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        r => r?,
    }
    File::create_new(mac)?;
    mount(sock, mac, "", libc::MS_BIND, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_comes_from_the_mac() {
        assert_eq!(path("quiet firdock.sock=/Users/me/.firdock/run/docker.sock firdock.docker").as_deref(), Some("/Users/me/.firdock/run/docker.sock"));
        assert_eq!(path("firdock.sock=/Volumes/My\\040Disk/a\\042b\\134/docker.sock").as_deref(), Some("/Volumes/My Disk/a\"b\\/docker.sock"));
        assert_eq!(path("quiet firdock.docker"), None);
        assert_eq!(path("firdock.sock="), None);
    }
}
