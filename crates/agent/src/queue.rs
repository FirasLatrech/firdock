// Packets that the kernel holds until we've said what becomes of them (NFQUEUE), and connections it should
// forget. Both speak netlink.
use crate::netlink::Netlink;
use std::io::Result;
use std::net::{Ipv4Addr, SocketAddrV4};

const REQUEST: u16 = 1;
const NESTED: u16 = 0x8000;
// The kernel's packet queues.
const PACKET: u16 = 0x300;
const VERDICT: u16 = 0x301;
const CONFIG: u16 = 0x302;
const DROP: u32 = 0;
const ACCEPT: u32 = 1;
// Its table of connections.
const DELETE: u16 = 0x102;
// The headers are enough, also of a packet inside an ICMP error.
const COPY: u32 = 128;
const MAX_HELD: u32 = 8192;

pub const TCP: u8 = 6;
const ICMP: u8 = 1;

/// From where to where a packet goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Flow {
    pub proto: u8,
    pub from: SocketAddrV4,
    pub to: SocketAddrV4,
}

#[derive(Debug, PartialEq)]
pub struct Held {
    pub queue: u16,
    pub id: u32,
    pub flow: Flow,
    /// An answer to this flow, not a part of it.
    pub answer: bool,
}

fn attribute(kind: u16, value: &[u8]) -> Vec<u8> {
    let mut a = [(4 + value.len() as u16).to_ne_bytes(), kind.to_ne_bytes()].concat();
    a.extend(value);
    a.resize(a.len().next_multiple_of(4), 0);
    a
}

fn message(kind: u16, family: u8, queue: u16, attributes: &[Vec<u8>]) -> Vec<u8> {
    let body = attributes.concat();
    let mut m = (20 + body.len() as u32).to_ne_bytes().to_vec();
    m.extend([kind.to_ne_bytes(), REQUEST.to_ne_bytes()].concat());
    m.extend([0, 0, 0, 0, 0, 0, 0, 0, family, 0]);
    m.extend(queue.to_be_bytes());
    m.extend(body);
    m
}

fn attributes(mut b: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let len = u16::from_ne_bytes([*b.first()?, *b.get(1)?]) as usize;
        let kind = u16::from_ne_bytes([*b.get(2)?, *b.get(3)?]) & !(NESTED | 0x4000);
        let value = b.get(4..len)?;
        b = b.get(len.next_multiple_of(4)..).unwrap_or_default();
        Some((kind, value))
    })
}

fn flow(packet: &[u8]) -> Option<Flow> {
    let header = (packet.first()? & 15) as usize * 4;
    let address = |at: usize| Some(Ipv4Addr::from(<[u8; 4]>::try_from(packet.get(at..at + 4)?).ok()?));
    let port = |at: usize| Some(u16::from_be_bytes([*packet.get(at)?, *packet.get(at + 1)?]));
    Some(Flow { proto: *packet.get(9)?, from: SocketAddrV4::new(address(12)?, port(header)?), to: SocketAddrV4::new(address(16)?, port(header + 2)?) })
}

fn held(m: &[u8]) -> Option<Held> {
    if m.get(4..6)? != PACKET.to_ne_bytes() {
        return None;
    }
    let body = m.get(20..)?;
    let find = |kind| attributes(body).find(|a| a.0 == kind).map(|a| a.1);
    let id = u32::from_be_bytes(find(1)?.get(..4)?.try_into().ok()?);
    let packet = find(10)?;
    let f = flow(packet)?;
    let queue = u16::from_be_bytes([m[18], m[19]]);
    if f.proto == ICMP {
        // An error quotes the packet that it's about.
        let header = (packet[0] & 15) as usize * 4;
        return Some(Held { queue, id, flow: flow(packet.get(header + 8..)?)?, answer: true });
    }
    let reset = f.proto == TCP && packet.get((packet[0] & 15) as usize * 4 + 13)? & 4 != 0;
    let flow = if reset { Flow { proto: TCP, from: f.to, to: f.from } } else { f };
    Some(Held { queue, id, flow, answer: reset })
}

pub struct Queue(Netlink);

impl Queue {
    /// Takes these queues over from the kernel.
    pub fn open(numbers: &[u16]) -> Result<Queue> {
        let link = Netlink::open(libc::NETLINK_NETFILTER, 0)?;
        for n in numbers {
            let bind = attribute(1, &[1, 0, 0, libc::AF_INET as u8]);
            let copy = attribute(2, &[&COPY.to_be_bytes()[..], &[2]].concat());
            link.send(&message(CONFIG, 0, *n, &[bind, copy, attribute(3, &MAX_HELD.to_be_bytes())]))?;
        }
        Ok(Queue(link))
    }

    pub async fn next(&self) -> Result<Held> {
        let mut buf = [0u8; 1024];
        loop {
            // Packets that got lost here are sent again by whoever sent them.
            if let Some(h) = held(self.0.receive(&mut buf).await?) {
                return Ok(h);
            }
        }
    }

    fn verdict(&self, h: &Held, what: u32, mark: u32) {
        let verdict = attribute(2, &[what.to_be_bytes(), h.id.to_be_bytes()].concat());
        // Fails only for a packet that the kernel doesn't hold any more.
        let _ = self.0.send(&message(VERDICT, 0, h.queue, &[verdict, attribute(3, &mark.to_be_bytes())]));
    }

    /// Lets a packet go on. The rules that come after see the mark.
    pub fn release(&self, h: &Held, mark: u32) {
        self.verdict(h, ACCEPT, mark);
    }

    /// Makes a packet get lost.
    pub fn lose(&self, h: &Held) {
        self.verdict(h, DROP, 0);
    }

    /// Makes the kernel forget where it leads a flow, so its next packet is a new one.
    pub fn forget(&self, f: &Flow, answer: bool) {
        // Known by an answer, it's known as the rules have changed it.
        let (kind, from, to) = if answer { (2, f.to, f.from) } else { (1, f.from, f.to) };
        let ip = attribute(1 | NESTED, &[attribute(1, &from.ip().octets()), attribute(2, &to.ip().octets())].concat());
        let ports = [attribute(1, &[f.proto]), attribute(2, &from.port().to_be_bytes()), attribute(3, &to.port().to_be_bytes())];
        let tuple = [ip, attribute(2 | NESTED, &ports.concat())].concat();
        let _ = self.0.send(&message(DELETE, libc::AF_INET as u8, 0, &[attribute(kind | NESTED, &tuple)]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDP: u8 = 17;

    fn packet(proto: u8, from: &str, to: &str, rest: &[u8]) -> Vec<u8> {
        let (from, to): (SocketAddrV4, SocketAddrV4) = (from.parse().unwrap(), to.parse().unwrap());
        let mut p = vec![0x45, 0, 0, 0, 0, 0, 0, 0, 64, proto, 0, 0];
        p.extend([from.ip().octets(), to.ip().octets()].concat());
        p.extend([from.port().to_be_bytes(), to.port().to_be_bytes()].concat());
        p.extend(rest);
        p
    }

    fn from_kernel(packet: &[u8]) -> Option<Held> {
        // The kernel sends other attributes along, some of an odd length.
        held(&message(PACKET, 2, 5, &[attribute(1, &[0, 0, 1, 2, 8, 0, 3]), attribute(5, &[0, 0, 0, 9]), attribute(9, &[1; 5]), attribute(10, packet)]))
    }

    fn a_flow(proto: u8) -> Flow {
        Flow { proto, from: "172.17.0.2:40000".parse().unwrap(), to: "198.19.249.2:3000".parse().unwrap() }
    }

    #[test]
    fn a_held_packet_says_where_it_goes() {
        let syn = packet(TCP, "172.17.0.2:40000", "198.19.249.2:3000", &[0, 0, 0, 1, 0, 0, 0, 0, 0xa0, 2, 0, 0]);
        assert_eq!(from_kernel(&syn), Some(Held { queue: 5, id: 258, flow: a_flow(TCP), answer: false }));
        assert_eq!(from_kernel(&packet(UDP, "172.17.0.2:40000", "198.19.249.2:3000", b"hi")).unwrap().flow, a_flow(UDP));
    }

    #[test]
    fn a_refusal_is_about_the_flow_it_refuses() {
        let reset = packet(TCP, "198.19.249.2:3000", "172.17.0.2:40000", &[0, 0, 0, 0, 0, 0, 0, 2, 0x50, 0x14, 0, 0]);
        assert_eq!(from_kernel(&reset), Some(Held { queue: 5, id: 258, flow: a_flow(TCP), answer: true }));
        let mut error = packet(ICMP, "192.168.64.1:0", "172.17.0.2:0", &[]);
        error.truncate(20);
        error.extend([3, 3, 0, 0, 0, 0, 0, 0]);
        error.extend(packet(UDP, "172.17.0.2:40000", "198.19.249.2:3000", &[0, 10, 0, 0]));
        assert_eq!(from_kernel(&error), Some(Held { queue: 5, id: 258, flow: a_flow(UDP), answer: true }));
    }

    #[test]
    fn whatever_is_cut_short_is_nothing() {
        let whole = message(PACKET, 2, 5, &[attribute(1, &[0, 0, 1, 2, 8, 0, 3]), attribute(10, &packet(TCP, "1.2.3.4:5", "6.7.8.9:10", &[0; 12]))]);
        for n in 0..whole.len() {
            let _ = held(&whole[..n]);
        }
        assert!(held(&whole).is_some());
        assert_eq!(held(&message(2, 0, 0, &[attribute(1, &[0; 8])])), None, "an error message");
        assert_eq!(attributes(&[0, 0, 0, 0]).count(), 0, "an attribute that says it has no length");
    }
}
