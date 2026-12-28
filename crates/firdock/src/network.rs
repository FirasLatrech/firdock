// The VM's network. Since macOS 26 an app can have one of its own. Nobody else is on it, so no other app's VM can take
// our address or try our ports, and there's room to give each container an address (crates/agent/src/own.rs).
//
// On an older macOS all VMs of all apps share one network, and macOS says which address each gets.
use objc2::rc::{Allocated, Retained};
use objc2::runtime::AnyClass;
use objc2::msg_send;
use objc2_virtualization::{VZNATNetworkDeviceAttachment, VZNetworkDeviceAttachment};
use std::ffi::{c_char, c_void, CStr};
use std::net::Ipv4Addr;
use std::time::Duration;

const LIBRARY: &CStr = c"/System/Library/Frameworks/vmnet.framework/vmnet";
// vmnet_mode_t and vmnet_return_t (vmnet/vmnet.h).
const SHARED_MODE: u32 = 1001;
const SUCCESS: u32 = 1000;
const MASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);
/// 192.168.215.0 and up. macOS's own choices begin at 64, and routers like the low ones. The daily app has the first.
const FIRST: u8 = 215;
const LAST: u8 = 250;
// The one we had before may still be on its way out.
const TRIES: u32 = 12;
const PAUSE: Duration = Duration::from_millis(25);

/// A network of 254 addresses: the first is the Mac's, the second the VM's.
pub struct Network {
    raw: *mut c_void,
    net: Ipv4Addr,
}
// SAFETY: vmnet's objects can be used from any thread.
unsafe impl Send for Network {}
unsafe impl Sync for Network {}

fn host(net: Ipv4Addr, n: u8) -> Ipv4Addr {
    let [a, b, c, _] = net.octets();
    Ipv4Addr::new(a, b, c, n)
}

impl Network {
    pub fn vm(&self) -> Ipv4Addr {
        host(self.net, 2)
    }

    /// Makes one, or returns None where that's impossible. `chosen` is what the user wants, if they've said.
    pub fn make(home: &str, chosen: Option<Ipv4Addr>) -> Option<Network> {
        let vmnet = Vmnet::load()?;
        let first = chosen.unwrap_or(Ipv4Addr::new(192, 168, favorite(home), 0));
        for _ in 0..TRIES {
            if let Some(raw) = vmnet.create(first) {
                return Some(Network { raw, net: first });
            }
            std::thread::sleep(PAUSE);
        }
        let taken = addresses();
        let others = (FIRST..=LAST).map(|n| Ipv4Addr::new(192, 168, n, 0));
        let made = others.filter(|net| !taken.iter().any(|t| overlap(*net, *t))).find_map(|net| Some(Network { raw: vmnet.create(net)?, net }));
        match &made {
            Some(n) if chosen.is_some() => eprintln!("the network {first} is in use, so this VM gets {}", n.net),
            Some(_) => {}
            None => eprintln!("macOS has no network of its own for this VM, so it shares the one of all VMs"),
        }
        made
    }
}

/// How the VM is connected: to its own network, or to the one that all VMs share.
pub fn attachment(own: Option<&Network>) -> Retained<VZNetworkDeviceAttachment> {
    let shared = || unsafe { VZNATNetworkDeviceAttachment::new() }.into_super();
    let (Some(n), Some(class)) = (own, AnyClass::get(c"VZVmnetNetworkDeviceAttachment")) else { return shared() };
    unsafe {
        let new: Allocated<VZNetworkDeviceAttachment> = msg_send![class, alloc];
        let made: Option<Retained<VZNetworkDeviceAttachment>> = msg_send![new, initWithNetwork: n.raw];
        made.unwrap_or_else(shared)
    }
}

/// The addresses this one would like, the same each time. Several Firdocks at once differ mostly.
fn favorite(home: &str) -> u8 {
    if crate::channel::stable() && std::env::var_os("FIRDOCK_HOME").is_none() {
        return FIRST;
    }
    let sum = home.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
    FIRST + 1 + (sum % u32::from(LAST - FIRST)) as u8
}

/// The networks this Mac is in: address and mask.
fn addresses() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let mut out = Vec::new();
    unsafe {
        let mut all = std::ptr::null_mut();
        if libc::getifaddrs(&mut all) != 0 {
            return out;
        }
        let ip = |a: *const libc::sockaddr| (!a.is_null() && (*a).sa_family == libc::AF_INET as u8).then(|| Ipv4Addr::from(u32::from_be((*a.cast::<libc::sockaddr_in>()).sin_addr.s_addr)));
        let mut at = all;
        while let Some(i) = at.as_ref() {
            if let Some(address) = ip(i.ifa_addr) {
                // The mask has no family of its own.
                let mask = (!i.ifa_netmask.is_null()).then(|| Ipv4Addr::from(u32::from_be((*i.ifa_netmask.cast::<libc::sockaddr_in>()).sin_addr.s_addr)));
                out.push((address, mask.unwrap_or(Ipv4Addr::BROADCAST)));
            }
            at = i.ifa_next;
        }
        libc::freeifaddrs(all);
    }
    out
}

fn overlap(net: Ipv4Addr, (address, mask): (Ipv4Addr, Ipv4Addr)) -> bool {
    let both = u32::from(MASK) & u32::from(mask);
    u32::from(net) & both == u32::from(address) & both
}

/// What of vmnet is needed. An older macOS doesn't have it, so it's looked up while running.
struct Vmnet {
    configuration: unsafe extern "C" fn(u32, *mut u32) -> *mut c_void,
    set_subnet: unsafe extern "C" fn(*mut c_void, *const u32, *const u32) -> u32,
    network: unsafe extern "C" fn(*mut c_void, *mut u32) -> *mut c_void,
}

impl Vmnet {
    fn load() -> Option<Vmnet> {
        unsafe {
            let lib = libc::dlopen(LIBRARY.as_ptr(), libc::RTLD_LAZY);
            if lib.is_null() || AnyClass::get(c"VZVmnetNetworkDeviceAttachment").is_none() {
                return None;
            }
            let find = |name: *const c_char| Some(libc::dlsym(lib, name)).filter(|f| !f.is_null());
            Some(Vmnet {
                configuration: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32, *mut u32) -> *mut c_void>(find(c"vmnet_network_configuration_create".as_ptr())?),
                set_subnet: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *const u32, *const u32) -> u32>(find(c"vmnet_network_configuration_set_ipv4_subnet".as_ptr())?),
                network: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut u32) -> *mut c_void>(find(c"vmnet_network_create".as_ptr())?),
            })
        }
    }

    /// None if someone else has these addresses. It lives as long as this process, like its VM.
    fn create(&self, net: Ipv4Addr) -> Option<*mut c_void> {
        let (mac, mask) = (u32::from(host(net, 1)).to_be(), u32::from(MASK).to_be());
        let mut said = 0;
        unsafe {
            let configuration = (self.configuration)(SHARED_MODE, &mut said);
            if configuration.is_null() || (self.set_subnet)(configuration, &mac, &mask) != SUCCESS {
                return None;
            }
            let network = (self.network)(configuration, &mut said);
            (!network.is_null()).then_some(network)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks_overlap_when_one_is_within_the_other() {
        let ip = |s: &str| s.parse::<Ipv4Addr>().unwrap();
        let net = ip("192.168.215.0");
        assert!(overlap(net, (ip("192.168.215.7"), ip("255.255.255.0"))));
        assert!(overlap(net, (ip("192.168.1.7"), ip("255.255.0.0"))), "a bigger one");
        assert!(overlap(net, (ip("192.168.215.130"), ip("255.255.255.128"))), "a smaller one");
        assert!(!overlap(net, (ip("192.168.214.7"), ip("255.255.255.0"))) && !overlap(net, (ip("10.0.0.1"), ip("255.0.0.0"))));
        assert!(!overlap(net, (ip("127.0.0.1"), ip("255.0.0.0"))));
    }

    #[test]
    fn the_favorite_stays_the_same() {
        let all: std::collections::HashSet<u8> = (0..200).map(|n| favorite(&format!("/tmp/x{n}"))).collect();
        assert!(all.iter().all(|n| (FIRST..=LAST).contains(n)) && all.len() > 20);
        assert_eq!(favorite("/tmp/a"), favorite("/tmp/a"));
        assert!(addresses().iter().any(|(a, _)| a.is_loopback()));
    }
}
