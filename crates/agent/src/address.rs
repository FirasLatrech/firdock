// The VM's address on the Mac's network. macOS hands it out and can hand out another one while the VM runs,
// for example after a long sleep.
use crate::netlink::Netlink;
use std::io::Result;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::LazyLock;
use tokio::sync::watch;

static ADDRESS: LazyLock<watch::Sender<Option<Ipv4Addr>>> = LazyLock::new(|| watch::Sender::new(None));

/// None until macOS has handed one out.
pub fn current() -> Option<Ipv4Addr> {
    *ADDRESS.borrow()
}

pub fn changes() -> watch::Receiver<Option<Ipv4Addr>> {
    ADDRESS.subscribe()
}

/// The Mac's own address on that network.
pub fn mac(vm: Ipv4Addr) -> Ipv4Addr {
    let o = vm.octets();
    Ipv4Addr::new(o[0], o[1], o[2], 1)
}

// The address that packets to the internet leave from, once there's a way there. Something in the VM may have
// a network of its own, like a VPN, so only eth0 counts.
fn ask_kernel() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    if unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_BINDTODEVICE, c"eth0".as_ptr().cast(), 5) } != 0 {
        return None;
    }
    s.connect("1.1.1.1:53").ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// Keeps it up to date. The kernel says when an address or a route changes.
pub async fn follow() -> Result<()> {
    let kernel = Netlink::open(libc::NETLINK_ROUTE, libc::RTMGRP_IPV4_IFADDR | libc::RTMGRP_IPV4_ROUTE)?;
    let mut news = [0; 4096];
    loop {
        // While a new one is on its way there is none, and nothing better than the old.
        let now = ask_kernel();
        let old = current();
        if now.is_some() && now != old {
            ADDRESS.send_replace(now);
        }
        kernel.receive(&mut news).await?;
    }
}
