// Containers and machines reach the Mac at an address that never changes, and they reach what the Mac itself
// can: also what listens only on its localhost.
//
// The first packet to a port waits in the kernel until the Mac has said who may connect there:
// - Everyone. It goes on to the Mac's own address, and from then on the kernel leads that port there without
//   asking, until someone is refused.
// - Only the Mac itself. Its daemon connects, and what follows goes over vsock.
// - Nobody. It's refused.
// So a port is open for a container exactly when it's open on the Mac, which scripts that wait for a service
// rely on. And what everyone may connect to is as fast as if the container had asked for the Mac's own address.
use crate::queue::{Flow, Held, Queue, TCP};
use crate::{address, relay};
use std::collections::hash_map::{Entry, HashMap};
use std::collections::HashSet;
use std::io::{Error, Result};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio_vsock::VsockStream;

/// What `host.docker.internal` and `host-gateway` stand for. firdock-init assigns it.
pub const ADDRESS: Ipv4Addr = Ipv4Addr::new(198, 19, 249, 2);
const TABLE: &str = "firdock-mac";
// The kernel's queues: for the first packet to a port, and for one that says something is wrong.
const FIRST: u16 = 6201;
const WRONG: u16 = 6202;
// Marks that tell the rules what the Mac has said.
const ITSELF: u32 = 0x0f1d_0001;
const NOBODY: u32 = 0x0f1d_0002;
// A program that has asked for a connection is there to take it.
const HANDSHAKE: Duration = Duration::from_secs(10);
const MAX_UDP_FLOWS: usize = 1024;

/// Who may connect to a port of the Mac.
enum Answer {
    Everyone,
    Itself,
    Nobody,
    /// Only the Mac itself, which has done so. This leads there.
    Connected(VsockStream),
}

static LINK: Mutex<Option<mpsc::UnboundedSender<String>>> = Mutex::new(None);
static NEXT: AtomicU32 = AtomicU32::new(0);
static ASKED: LazyLock<Mutex<HashMap<u32, oneshot::Sender<Answer>>>> = LazyLock::new(Default::default);
static HELD: LazyLock<Mutex<HashMap<Flow, Vec<Held>>>> = LazyLock::new(Default::default);
/// Who waits for a container's side of a connection to this port. The Mac's side is there already.
static EXPECTED: LazyLock<Mutex<HashMap<u16, Vec<oneshot::Sender<TcpStream>>>>> = LazyLock::new(Default::default);
/// Protocols and ports where everyone may connect, as the kernel has them.
static OPEN: LazyLock<tokio::sync::Mutex<HashSet<(u8, u16)>>> = LazyLock::new(Default::default);
static UDP_FLOWS: Semaphore = Semaphore::const_new(MAX_UDP_FLOWS);

// Other machines share the Mac's virtual network, behind eth0. All this is for ours only.
fn rules(mac: Ipv4Addr, listener: u16) -> String {
    format!(
        r#"table ip {TABLE}
delete table ip {TABLE}
table ip {TABLE} {{
    set open {{ type inet_proto . inet_service; }}
    chain arrives {{
        type filter hook prerouting priority mangle;
        iifname "eth0" ip daddr {ADDRESS} drop
        iifname "eth0" ct original ip daddr {ADDRESS} goto answers
        iifname != "lo" ip daddr {ADDRESS} goto asks
    }}
    chain starts {{
        type filter hook output priority mangle;
        ip daddr {ADDRESS} goto asks
    }}
    # The Mac refuses.
    chain answers {{
        ct status & assured == 0 tcp flags & rst == rst queue flags bypass to {WRONG}
        icmp type destination-unreachable icmp code port-unreachable queue flags bypass to {WRONG}
    }}
    # A first packet that comes a second time had no answer from the Mac.
    chain asks {{
        meta l4proto tcp tcp flags & (syn | ack) != syn return
        meta l4proto tcp ct status & confirmed == confirmed queue flags bypass to {WRONG}
        ct status & confirmed == confirmed return
        meta l4proto . th dport @open return
        meta l4proto {{ tcp, udp }} queue flags bypass to {FIRST}
    }}
    # Before Docker's own rules, which lead every address of the VM to published ports.
    chain leads-in {{
        type nat hook prerouting priority dstnat - 1;
        iifname != "eth0" ip daddr {ADDRESS} goto leads
    }}
    chain leads-out {{
        type nat hook output priority dstnat - 1;
        ip daddr {ADDRESS} goto leads
    }}
    chain leads {{
        meta l4proto icmp return
        meta l4proto tcp meta mark {ITSELF} dnat to {ADDRESS}:{listener}
        meta mark {{ {ITSELF}, {NOBODY} }} dnat to {ADDRESS}
        dnat to {mac}
    }}
    chain leaves {{
        type nat hook postrouting priority srcnat - 1;
        oifname "eth0" ct original ip daddr {ADDRESS} masquerade
    }}
    chain enters {{
        type filter hook input priority filter;
        ip daddr {ADDRESS} meta l4proto tcp ct status & dnat == 0 reject with tcp reset
        ip daddr {ADDRESS} meta l4proto udp meta mark {NOBODY} reject
    }}
}}
"#
    )
}

async fn nft(text: &str) -> bool {
    crate::ports::load("nft", &["-f", "-"], text).await
}

// The rules name the Mac's address, so they follow it.
async fn lead(listener: u16) {
    let mut address = address::changes();
    loop {
        let vm = *address.borrow_and_update();
        if let Some(vm) = vm {
            let mut open = OPEN.lock().await;
            open.clear();
            if !nft(&rules(address::mac(vm), listener)).await {
                eprintln!("agent: containers can't reach the Mac by name");
            }
        }
        if address.changed().await.is_err() {
            return;
        }
    }
}

async fn remember(f: &Flow, open: bool) {
    let port = (f.proto, f.to.port());
    let mut known = OPEN.lock().await;
    let how = if open { "add" } else { "delete" };
    if known.contains(&port) != open && nft(&format!("{how} element ip {TABLE} open {{ {} . {} }}", port.0, port.1)).await {
        match open {
            true => known.insert(port),
            false => known.remove(&port),
        };
    }
}

// None if there's nobody to ask.
async fn ask(what: &str, f: &Flow) -> Option<Answer> {
    let mac = address::mac(address::current()?);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (tell, told) = oneshot::channel();
    ASKED.lock().unwrap().insert(id, tell);
    let question = format!("{id} {what} {} {mac}:{}\n", if f.proto == TCP { "tcp" } else { "udp" }, f.to.port());
    let sent = LINK.lock().unwrap().as_ref().is_some_and(|l| l.send(question).is_ok());
    if !sent {
        ASKED.lock().unwrap().remove(&id);
    }
    told.await.ok()
}

fn answered(id: &str, answer: Answer) {
    let asked = id.parse::<u32>().ok().and_then(|id| ASKED.lock().unwrap().remove(&id));
    if let Some(tell) = asked {
        let _ = tell.send(answer);
    }
}

/// The Mac's daemon opens this, answers our questions on it, and closes it when it goes.
pub async fn link(s: VsockStream) {
    let (rd, mut wr) = tokio::io::split(s);
    let (tx, mut questions) = mpsc::unbounded_channel::<String>();
    *LINK.lock().unwrap() = Some(tx);
    let mut lines = BufReader::new(rd).lines();
    loop {
        tokio::select! {
            q = questions.recv() => match q {
                Some(q) if wr.write_all(q.as_bytes()).await.is_ok() => {}
                _ => break,
            },
            l = lines.next_line() => match l.ok().flatten().as_deref().and_then(|l| l.split_once(' ')) {
                Some((id, "everyone")) => answered(id, Answer::Everyone),
                Some((id, "itself")) => answered(id, Answer::Itself),
                Some((id, _)) => answered(id, Answer::Nobody),
                None => break,
            },
        }
    }
    // Whoever still waits for an answer won't get one.
    drop(questions);
    ASKED.lock().unwrap().clear();
}

/// The daemon has connected to the port in this question, and `s` leads there.
pub fn connected(id: &str, s: VsockStream) {
    answered(id, Answer::Connected(s));
}

async fn first(q: Arc<Queue>, h: Held) {
    let flow = h.flow;
    // More can come before there's an answer. They all go the same way.
    match HELD.lock().unwrap().entry(flow) {
        Entry::Occupied(mut e) => return e.get_mut().push(h),
        Entry::Vacant(e) => e.insert(vec![h]),
    };
    let release = |mark| {
        for h in HELD.lock().unwrap().remove(&flow).into_iter().flatten() {
            q.release(&h, mark);
        }
    };
    match ask("connect", &flow).await {
        Some(Answer::Connected(mac)) if flow.proto == TCP => {
            let (tx, container) = oneshot::channel();
            EXPECTED.lock().unwrap().entry(flow.to.port()).or_default().push(tx);
            release(ITSELF);
            match tokio::time::timeout(HANDSHAKE, container).await {
                Ok(Ok(c)) => relay::tunnel_tcp(c, mac).await,
                _ => EXPECTED.lock().unwrap().entry(flow.to.port()).or_default().retain(|e| !e.is_closed()),
            }
        }
        Some(Answer::Connected(mac)) => {
            let Ok(_one) = UDP_FLOWS.try_acquire() else { return release(NOBODY) };
            // Fails if a program in the VM has this port on all addresses. Then it's as if the Mac hadn't.
            let Ok(container) = udp_socket(&flow) else { return release(NOBODY) };
            release(ITSELF);
            relay::datagrams(container, mac).await;
            // Whatever comes later is the first packet of something new.
            q.forget(&flow, false);
        }
        Some(Answer::Everyone) => {
            release(0);
            remember(&flow, true).await;
        }
        Some(Answer::Itself | Answer::Nobody) => release(NOBODY),
        None => release(0),
    }
}

// A port where everyone could connect has refused someone, or says nothing. That's what it looks like when it
// now belongs to a program that only the Mac itself can connect to.
async fn wrong(q: Arc<Queue>, h: Held) {
    let answer = ask("who", &h.flow).await;
    if !matches!(answer, None | Some(Answer::Everyone)) {
        remember(&h.flow, false).await;
    }
    match answer {
        None | Some(Answer::Everyone) => q.release(&h, 0),
        Some(Answer::Nobody) if h.answer => q.release(&h, 0),
        _ => {
            // Whoever sent it tries again, and that will be the first packet of something new.
            q.forget(&h.flow, h.answer);
            q.lose(&h);
        }
    }
}

// Has the Mac's address, so the container sees its answers come from there. A flow each, all on the same port.
fn udp_socket(f: &Flow) -> Result<UdpSocket> {
    let address = |a: SocketAddrV4| libc::sockaddr_in {
        sin_family: libc::AF_INET as _,
        sin_port: a.port().to_be(),
        sin_addr: libc::in_addr { s_addr: u32::from(*a.ip()).to_be() },
        sin_zero: [0; 8],
    };
    let (here, there, on) = (address(f.to), address(f.from), 1);
    let len = std::mem::size_of_val(&here) as u32;
    let check = |r| if r < 0 { Err(Error::last_os_error()) } else { Ok(r) };
    unsafe {
        let s = OwnedFd::from_raw_fd(check(libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, 0))?);
        check(libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_REUSEADDR, (&raw const on).cast(), 4))?;
        check(libc::bind(s.as_raw_fd(), (&raw const here).cast(), len))?;
        check(libc::connect(s.as_raw_fd(), (&raw const there).cast(), len))?;
        UdpSocket::from_std(s.into())
    }
}

// The port that a container has connected to, before the rules led it to our listener.
fn wanted_port(c: &TcpStream) -> Option<u16> {
    let mut to: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of_val(&to) as u32;
    let r = unsafe { libc::getsockopt(c.as_raw_fd(), libc::SOL_IP, libc::SO_ORIGINAL_DST, (&raw mut to).cast(), &mut len) };
    (r == 0).then(|| u16::from_be(to.sin_port))
}

async fn serve(l: TcpListener) {
    loop {
        let Ok((mut c, _)) = l.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Some(port) = wanted_port(&c) else { continue };
        let mut expected = EXPECTED.lock().unwrap();
        // One is as good as the other: nothing has been said on any of them yet.
        while let Some(e) = expected.get_mut(&port).and_then(Vec::pop) {
            match e.send(c) {
                Ok(()) => break,
                Err(back) => c = back,
            }
        }
    }
}

pub async fn run() -> Result<()> {
    let l = TcpListener::bind((ADDRESS, 0)).await?;
    let q = Arc::new(Queue::open(&[FIRST, WRONG])?);
    tokio::spawn(lead(l.local_addr()?.port()));
    tokio::spawn(serve(l));
    loop {
        let h = q.next().await?;
        match h.queue {
            FIRST => tokio::spawn(first(q.clone(), h)),
            _ => tokio::spawn(wrong(q.clone(), h)),
        };
    }
}
