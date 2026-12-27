// A line to the kernel's network code.
use std::io::{Error, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use tokio::io::unix::AsyncFd;

pub struct Netlink(AsyncFd<OwnedFd>);

impl Netlink {
    /// `groups` are the announcements to listen to.
    pub fn open(protocol: libc::c_int, groups: libc::c_int) -> Result<Netlink> {
        let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, protocol) };
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut us: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        us.nl_family = libc::AF_NETLINK as _;
        us.nl_groups = groups as u32;
        if unsafe { libc::bind(fd.as_raw_fd(), (&raw const us).cast(), std::mem::size_of_val(&us) as u32) } != 0 {
            return Err(Error::last_os_error());
        }
        // Room for a burst of messages.
        let room: libc::c_int = 4 << 20;
        unsafe { libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUFFORCE, (&raw const room).cast(), 4) };
        // It's ours alone, and stays open for as long as this lives.
        Ok(Netlink(unsafe { AsyncFd::register(fd)? }))
    }

    /// The kernel has done what it was told when this returns.
    pub fn send(&self, message: &[u8]) -> Result<()> {
        match unsafe { libc::send(self.0.as_raw_fd(), message.as_ptr().cast(), message.len(), 0) } {
            n if n < 0 => Err(Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// The next message. An empty one means that some got lost, because they came too fast.
    pub async fn receive<'a>(&self, buf: &'a mut [u8]) -> Result<&'a [u8]> {
        loop {
            let mut ready = self.0.readable().await?;
            let read = ready.try_io(|fd| match unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) } {
                n if n < 0 => Err(Error::last_os_error()),
                n => Ok(n as usize),
            });
            match read {
                Ok(Ok(n)) => return Ok(&buf[..n]),
                Ok(Err(e)) if e.raw_os_error() == Some(libc::ENOBUFS) => return Ok(&[]),
                Ok(Err(e)) => return Err(e),
                Err(_) => continue,
            }
        }
    }
}
