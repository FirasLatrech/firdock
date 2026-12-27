// Lets containers reach what listens on this Mac (crates/agent/src/localhost.rs). The guest asks who may connect
// to a port. If that's only the Mac itself, we do, and the guest gets the connection.
use crate::daemon::{PORT_CONTROL, PORT_DIAL};
use crate::relay;
use crate::vm::Vm;
use std::collections::HashMap;
use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::{TcpStream, UdpSocket, UnixStream};

/// One of macOS's lists of all its sockets.
struct List {
    name: &'static CStr,
    /// Where struct xinpcb64 (netinet/in_pcb.h) begins in what it says about a socket.
    start: usize,
    /// Where the listed socket has what it only has when someone can connect to it.
    ready: (usize, &'static [u8]),
    last: tokio::sync::Mutex<Option<Reading>>,
}

struct Reading {
    began: Instant,
    took: Duration,
    /// What it said, while others may want to know too.
    all: Option<Arc<Vec<u8>>>,
}

// The state of a connection, "listening" (struct xtcpcb64 in netinet/tcp_var.h).
static TCP: List = List { name: c"net.inet.tcp.pcblist64", start: 4, ready: (292, &1i32.to_ne_bytes()), last: tokio::sync::Mutex::const_new(None) };
// The port at the other end. A socket that has one only takes what comes from there.
static UDP: List = List { name: c"net.inet.udp.pcblist64", start: 0, ready: (16, &[0, 0]), last: tokio::sync::Mutex::const_new(None) };
// In struct xinpcb64.
const PORT: usize = 18;
const FAMILIES: usize = 92;
const ADDRESS: usize = 112;
const IPV4: u8 = 1;
const IPV6: u8 = 2;

/// Who may connect to a port.
#[derive(Debug, PartialEq)]
enum Who {
    Everyone,
    /// Only this Mac, at this address.
    Itself(IpAddr),
    Nobody,
}

/// Every socket of this Mac. To try a connection instead would disturb whatever listens there: some programs
/// serve one and end.
fn sockets(kind: &List) -> Option<Vec<u8>> {
    let ask = |list: *mut u8, len: &mut usize| unsafe { libc::sysctlbyname(kind.name.as_ptr(), list.cast(), len, std::ptr::null_mut(), 0) == 0 };
    // More can come between the two questions.
    for _ in 0..5 {
        let mut len = 0;
        if !ask(std::ptr::null_mut(), &mut len) {
            return None;
        }
        let mut list = vec![0; len * 2];
        len = list.len();
        if ask(list.as_mut_ptr(), &mut len) {
            list.truncate(len);
            return Some(list);
        }
    }
    None
}

// Nobody on this Mac can connect to anything while macOS writes the list, which takes a millisecond when there are
// a thousand sockets, and questions can come by the hundred. So a list is good for everyone who asked before it was
// begun, and most of the time none is read.
async fn who_now(kind: &List, mac: Ipv4Addr, port: u16) -> Who {
    let asked = Instant::now();
    let mut last = kind.last.lock().await;
    if last.as_ref().is_none_or(|l| l.began < asked || l.all.is_none()) {
        if let Some(l) = &*last {
            tokio::time::sleep_until((l.began + 5 * l.took).into()).await;
        }
        let began = Instant::now();
        let all = sockets(kind).map(Arc::new);
        *last = Some(Reading { began, took: began.elapsed(), all });
    }
    let list = last.as_ref().and_then(|l| l.all.clone());
    drop(last);
    // Without a list, it's the way it was before anyone asked.
    let found = list.map_or(Who::Everyone, |all| who(kind, &all, mac, port));
    // Whoever comes now needs a new one.
    if let Ok(mut last) = kind.last.try_lock() {
        last.iter_mut().for_each(|l| l.all = None);
    }
    found
}

// Each description begins with its length, and so does what comes before the first and after the last.
fn who(kind: &List, mut list: &[u8], mac: Ipv4Addr, port: u16) -> Who {
    let (mut v4, mut v6) = (false, false);
    while let Some(len) = list.first_chunk().map(|n| u32::from_ne_bytes(*n) as usize).filter(|n| (4..=list.len()).contains(n)) {
        let (socket, rest) = list.split_at(len);
        list = rest;
        let ready = socket.get(kind.ready.0..).is_some_and(|s| s.starts_with(kind.ready.1));
        let Some(socket) = socket.get(kind.start..).filter(|s| ready && s.len() >= ADDRESS + 16 && s[PORT..PORT + 2] == port.to_be_bytes()) else { continue };
        let at: [u8; 16] = socket[ADDRESS..ADDRESS + 16].try_into().unwrap();
        let (at4, at6) = (Ipv4Addr::new(at[12], at[13], at[14], at[15]), Ipv6Addr::from(at));
        if socket[FAMILIES] & IPV4 != 0 {
            if at4.is_unspecified() || at4 == mac {
                return Who::Everyone;
            }
            v4 |= at4 == Ipv4Addr::LOCALHOST;
        } else if socket[FAMILIES] & IPV6 != 0 {
            // The VM has no IPv6 way to the Mac.
            v6 |= at6.is_unspecified() || at6 == Ipv6Addr::LOCALHOST;
        }
    }
    match (v4, v6) {
        (true, _) => Who::Itself(Ipv4Addr::LOCALHOST.into()),
        (_, true) => Who::Itself(Ipv6Addr::LOCALHOST.into()),
        _ => Who::Nobody,
    }
}

/// Where a TCP port that only this Mac can connect to was found, and when.
static FOUND: LazyLock<Mutex<HashMap<u16, (IpAddr, Instant)>>> = LazyLock::new(Default::default);
// The list has every connection of the last half minute too, so with many of them it takes long to read. What
// it said holds for a moment, if connecting works.
const HOLDS: Duration = Duration::from_secs(5);

static OURS: Mutex<Vec<u16>> = Mutex::new(Vec::new());

/// A port that we hold for this Mac only, though it looks like it's for everyone.
pub struct Ours(u16);

impl Ours {
    pub fn new(port: u16) -> Ours {
        OURS.lock().unwrap().push(port);
        Ours(port)
    }
}

impl Drop for Ours {
    fn drop(&mut self) {
        let mut ours = OURS.lock().unwrap();
        if let Some(at) = ours.iter().position(|p| *p == self.0) {
            ours.swap_remove(at);
        }
    }
}

// The way to the guest that answers this question.
async fn guest(vm: &Vm, id: &str) -> Option<UnixStream> {
    let mut g = vm.connect(PORT_DIAL).await.ok()?;
    g.write_all(format!("localhost {id}\n").as_bytes()).await.ok()?;
    Some(g)
}

// Connects the guest to a port of this Mac for as long as that lasts. None if it can't.
async fn connect(vm: &Vm, id: &str, kind: &str, to: SocketAddr) -> Option<()> {
    if kind == "tcp" {
        let c = TcpStream::connect(to).await.ok()?;
        relay::tunnel_tcp(c, guest(vm, id).await?).await;
    } else {
        let s = UdpSocket::bind((to.ip(), 0)).await.ok()?;
        s.connect(to).await.ok()?;
        relay::datagrams(s, guest(vm, id).await?).await;
    }
    Some(())
}

// Every question gets an answer, because someone's connection is waiting for it.
async fn answer(vm: Arc<Vm>, line: Arc<tokio::sync::Mutex<OwnedWriteHalf>>, question: String) {
    let [id, what, kind, to] = question.split(' ').collect::<Vec<_>>()[..] else { return };
    let Ok(to) = to.parse::<SocketAddrV4>() else { return };
    let found = FOUND.lock().unwrap().get(&to.port()).filter(|f| what == "connect" && kind == "tcp" && f.1.elapsed() < HOLDS).map(|f| f.0);
    if let Some(at) = found {
        if connect(&vm, id, kind, SocketAddr::new(at, to.port())).await.is_some() {
            return;
        }
    }
    let ours = kind == "tcp" && OURS.lock().unwrap().contains(&to.port());
    let who = match ours {
        true => Who::Itself(Ipv4Addr::LOCALHOST.into()),
        false => who_now(if kind == "tcp" { &TCP } else { &UDP }, *to.ip(), to.port()).await,
    };
    if let (Who::Itself(at), "tcp") = (&who, kind) {
        FOUND.lock().unwrap().insert(to.port(), (*at, Instant::now()));
    }
    let said = match who {
        Who::Everyone => "everyone",
        Who::Itself(at) if what == "connect" => match connect(&vm, id, kind, SocketAddr::new(at, to.port())).await {
            Some(()) => return,
            None => "nobody",
        },
        Who::Itself(_) => "itself",
        Who::Nobody => "nobody",
    };
    let _ = line.lock().await.write_all(format!("{id} {said}\n").as_bytes()).await;
}

/// Answers the guest's questions for as long as the VM runs.
pub async fn serve(vm: Arc<Vm>) {
    loop {
        if let Ok(mut s) = vm.connect(PORT_CONTROL).await {
            if s.write_all(b"localhost\n").await.is_ok() {
                let (rd, wr) = s.into_split();
                let wr = Arc::new(tokio::sync::Mutex::new(wr));
                let mut questions = BufReader::new(rd).lines();
                while let Ok(Some(q)) = questions.next_line().await {
                    tokio::spawn(answer(vm.clone(), wr.clone(), q));
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const MAC: Ipv4Addr = Ipv4Addr::new(192, 168, 64, 1);

    fn now(kind: &List, port: u16) -> Who {
        who(kind, &sockets(kind).unwrap(), MAC, port)
    }

    // With real sockets, because it's macOS that decides what its list looks like.
    #[test]
    fn who_may_connect_is_seen_without_connecting() {
        let on = |at: &str| {
            let l = TcpListener::bind(at).unwrap();
            let port = l.local_addr().unwrap().port();
            (l, port)
        };
        let (all, a) = on("0.0.0.0:0");
        let (v4, b) = on("127.0.0.1:0");
        let (v6, c) = on("[::1]:0");
        // Takes IPv4 too.
        let (both, d) = on("[::]:0");
        assert_eq!(now(&TCP, a), Who::Everyone);
        assert_eq!(now(&TCP, b), Who::Itself(Ipv4Addr::LOCALHOST.into()));
        assert_eq!(now(&TCP, c), Who::Itself(Ipv6Addr::LOCALHOST.into()));
        assert_eq!(now(&TCP, d), Who::Everyone);
        // A connection that's still open isn't somebody who listens.
        let _client = std::net::TcpStream::connect(("127.0.0.1", b)).unwrap();
        let _server = v4.accept().unwrap();
        for l in [all, v4, v6, both] {
            l.set_nonblocking(true).unwrap();
            assert!(l.accept().is_err(), "nobody has knocked");
        }
        for port in [a, b, c, d] {
            assert_eq!(now(&TCP, port), Who::Nobody);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_port_that_has_just_opened_is_open_however_many_ask() {
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let others: Vec<_> = (0..8)
            .map(|_| {
                let done = done.clone();
                tokio::spawn(async move {
                    while !done.load(std::sync::atomic::Ordering::Relaxed) {
                        who_now(&TCP, MAC, 1).await;
                    }
                })
            })
            .collect();
        let mut late = 0;
        for _ in 0..300 {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            assert_eq!(who_now(&TCP, MAC, port).await, Who::Itself(Ipv4Addr::LOCALHOST.into()));
            drop(l);
            // A program that another test is starting right now has the socket too, until it runs.
            while who_now(&TCP, MAC, port).await != Who::Nobody {
                late += 1;
                assert!(late < 30, "old lists are used");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        for o in others {
            o.await.unwrap();
        }
    }

    #[test]
    fn who_takes_datagrams() {
        let on = |at: &str| std::net::UdpSocket::bind(at).unwrap();
        let port = |s: &std::net::UdpSocket| s.local_addr().unwrap().port();
        let (all, v4, v6) = (on("0.0.0.0:0"), on("127.0.0.1:0"), on("[::1]:0"));
        assert_eq!(now(&UDP, port(&all)), Who::Everyone);
        assert_eq!(now(&UDP, port(&v4)), Who::Itself(Ipv4Addr::LOCALHOST.into()));
        assert_eq!(now(&UDP, port(&v6)), Who::Itself(Ipv6Addr::LOCALHOST.into()));
        // It only takes answers now, like a program that has asked something itself.
        v4.connect(("127.0.0.1", port(&all))).unwrap();
        assert_eq!(now(&UDP, port(&v4)), Who::Nobody);
    }

    fn socket(port: u16, families: u8, at: IpAddr, state: i32) -> Vec<u8> {
        let mut s = vec![0; 472];
        s[..4].copy_from_slice(&472u32.to_ne_bytes());
        s[4 + PORT..4 + PORT + 2].copy_from_slice(&port.to_be_bytes());
        s[4 + FAMILIES] = families;
        let at = match at {
            IpAddr::V4(a) => [[0; 12].as_slice(), &a.octets()].concat(),
            IpAddr::V6(a) => a.octets().to_vec(),
        };
        s[4 + ADDRESS..4 + ADDRESS + 16].copy_from_slice(&at);
        s[292..296].copy_from_slice(&state.to_ne_bytes());
        s
    }

    #[test]
    fn who_wins_when_several_listen() {
        let end = [24u32.to_ne_bytes().as_slice(), &[0; 20]].concat();
        let list = |s: &[Vec<u8>]| [end.clone(), s.concat(), end.clone()].concat();
        let who = |list: &[u8], mac, port| who(&TCP, list, mac, port);
        let ip = |a: &str| a.parse::<IpAddr>().unwrap();
        let (here4, here6) = (socket(80, IPV4, ip("127.0.0.1"), 1), socket(80, IPV6, ip("::1"), 1));
        let (lan, vm) = (socket(80, IPV4, ip("192.168.1.7"), 1), socket(80, IPV4, ip("192.168.64.1"), 1));
        assert_eq!(who(&list(&[here6.clone(), here4.clone()]), MAC, 80), Who::Itself(ip("127.0.0.1")));
        assert_eq!(who(&list(&[here6.clone()]), MAC, 80), Who::Itself(ip("::1")));
        // Only for IPv6, so the VM can't get there by itself.
        assert_eq!(who(&list(&[socket(80, IPV6, ip("::"), 1)]), MAC, 80), Who::Itself(ip("::1")));
        assert_eq!(who(&list(&[here4.clone(), vm]), MAC, 80), Who::Everyone, "the way that was there before");
        assert_eq!(who(&list(&[lan]), MAC, 80), Who::Nobody, "neither the VM nor localhost gets there");
        assert_eq!(who(&list(&[here4.clone()]), MAC, 81), Who::Nobody);
        assert_eq!(who(&list(&[socket(80, IPV4, ip("127.0.0.1"), 4)]), MAC, 80), Who::Nobody, "a connection");
        let whole = list(&[here4]);
        for n in 0..whole.len() {
            who(&whole[..n], MAC, 80);
        }
        assert_eq!(who(&[0; 64], MAC, 80), Who::Nobody);
    }
}
