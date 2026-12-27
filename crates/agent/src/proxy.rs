// Sends web traffic the way macOS would: through the proxy that's set there, or straight on. macOS is asked
// about every connection (crates/firdock/src/macos.rs), so what changes there counts from the next one on.
//
// There are two ways in. A Docker that starts while macOS has a proxy is given ours, and leaves it to us to find
// registries: in some companies only the proxy can look up their names. Everyone else in the VM knows nothing
// of proxies. While macOS has one, the firewall leads their connections to web servers on the internet here,
// from containers, builds, machines, and a Docker that was running already. What they say first names the server.
//
// If someone has set proxies of their own in daemon.json, none of this happens.
use crate::{mac, machines, ports, relay, state};
use std::io::{Error, ErrorKind, Result};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream, UnixStream};
use tokio::sync::{Mutex, Semaphore};

// Only the engine and containers on the VM's own network get to this one. It can reach every container, and the
// others mustn't.
const FOR_DOCKER: &str = "127.0.0.1:64128";
const LED_HERE: &str = "198.19.249.1:64129";
const CHAIN: &str = "FIRDOCK-PROXY";
/// Marks our own connections, so the firewall lets them go.
const MARK: u32 = 0xf1d0;
/// No proxy is needed for these: this VM, home and company networks, VPNs, and names made up by proxy apps.
const NEAR: [&str; 9] = ["0.0.0.0/8", "10.0.0.0/8", "100.64.0.0/10", "127.0.0.0/8", "169.254.0.0/16", "172.16.0.0/12", "192.168.0.0/16", "198.18.0.0/15", "224.0.0.0/3"];
const OPENING: Duration = Duration::from_secs(30);
/// More than this at once can only be a proxy whose own connections come back here, each of them starting another
/// one. Refusing the last ends them all.
const MAX_LED: usize = 2000;
/// Web clients speak first. If one doesn't, it's something else.
const FIRST_WORDS: Duration = Duration::from_secs(1);
const MAX_HEAD: usize = 64 * 1024;
const FIRST_READ: usize = 4096;

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}
type Link = Box<dyn Stream>;

static ON: AtomicBool = AtomicBool::new(false);

/// Has to come before Docker starts.
pub fn start() {
    let on = std::fs::read_to_string("/proc/cmdline").is_ok_and(|c| c.split_whitespace().any(|w| w == "firdock.proxies"));
    tokio::spawn(serve(FOR_DOCKER, |c| async { drop(asked(c).await) }));
    tokio::spawn(serve(LED_HERE, |c| async { drop(led(c).await) }));
    if on {
        ON.store(true, Ordering::SeqCst);
        tokio::spawn(lead(true));
    }
}

/// Whether macOS has a proxy now.
pub async fn set(on: bool) {
    ON.store(on, Ordering::SeqCst);
    lead(on).await;
}

/// Docker starts, maybe with other settings, so it's decided again whose proxies count.
pub fn settings_may_have_changed() {
    tokio::spawn(lead(ON.load(Ordering::SeqCst)));
}

fn is_ours() -> bool {
    !crate::settings::current().proxies
}

/// What Docker is told of proxies when it starts.
pub fn for_docker() -> Vec<(&'static str, String)> {
    match ON.load(Ordering::SeqCst) && is_ours() {
        true => ["HTTP_PROXY", "HTTPS_PROXY"].map(|name| (name, format!("http://{FOR_DOCKER}"))).to_vec(),
        false => Vec::new(),
    }
}

/// The chain that leads web connections here, or an empty one. The first time it's also put to use.
fn rules(on: bool, first: bool) -> String {
    let near = NEAR.map(|net| format!("-A {CHAIN} -d {net} -j RETURN\n")).concat();
    let web = [80, 443].map(|port| format!("-A {CHAIN} -p tcp --dport {port} -j DNAT --to-destination {LED_HERE}\n")).concat();
    // What comes in through eth0 is the Mac, on its way to a container.
    let everyone = format!("-I PREROUTING ! -i eth0 -p tcp -j {CHAIN}\n-I OUTPUT -p tcp -m mark ! --mark {MARK} -j {CHAIN}\n");
    format!("*nat\n:{CHAIN} - [0:0]\n{}{}COMMIT\n", if on { near + &web } else { String::new() }, if first { &everyone } else { "" })
}

async fn lead(on: bool) {
    static LED: Mutex<bool> = Mutex::const_new(false);
    let mut led = LED.lock().await;
    let on = on && is_ours();
    if !on && !*led {
        return;
    }
    if ports::load("iptables-restore", &["-w", "--noflush"], &rules(on, !*led)).await {
        *led = true;
    } else {
        eprintln!("agent: containers don't use the Mac's proxy, because the firewall refused");
    }
}

async fn serve<F, Fut>(address: &'static str, handler: F)
where
    F: Fn(TcpStream) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let l = match TcpListener::bind(address).await {
        Ok(l) => l,
        Err(e) => return eprintln!("agent: no proxy on {address}: {e}"),
    };
    loop {
        match l.accept().await {
            Ok((c, _)) => {
                let _ = c.set_nodelay(true);
                tokio::spawn(handler(c));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

// ---- To the server

/// Where a connection leads that was opened for someone.
enum Way {
    /// To the server. If there's a proxy on the way, it has done its part.
    Server(Link),
    /// To an HTTP proxy that has to be sent whole URLs.
    Proxy(Link),
}

async fn connect(to: SocketAddr) -> Result<TcpStream> {
    let s = if to.is_ipv4() { TcpSocket::new_v4()? } else { TcpSocket::new_v6()? };
    let mark = MARK;
    let size = std::mem::size_of_val(&mark) as u32;
    if unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_MARK, (&raw const mark).cast(), size) } != 0 {
        return Err(Error::last_os_error());
    }
    s.set_nodelay(true)?;
    s.connect(to).await
}

async fn connect_name(host: &str, port: u16) -> std::result::Result<Link, String> {
    let mut failed = format!("{host}: no such host");
    for to in tokio::net::lookup_host((host, port)).await.map_err(|_| failed.clone())? {
        match connect(to).await {
            Ok(s) => return Ok(Box::new(s)),
            Err(e) => failed = format!("{host}:{port}: {e}"),
        }
    }
    Err(failed)
}

/// The address that the VM has on the way to another one.
fn own_address(to: Ipv4Addr) -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect((to, 9)).ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

/// Whether an address belongs to the VM, one of its networks or the Mac. No proxy could get there.
fn is_inside(host: &str) -> bool {
    let Ok(IpAddr::V4(to)) = host.parse() else { return false };
    match (own_address(to), own_address(Ipv4Addr::new(1, 1, 1, 1))) {
        // Out to the internet. The Mac is the VM's neighbour there.
        (Some(IpAddr::V4(a)), Some(IpAddr::V4(b))) if a == b => a.octets()[..3] == to.octets()[..3],
        _ => true,
    }
}

fn with_port(host: &str, port: u16) -> String {
    if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

fn host_and_port(s: &str, default: u16) -> Option<(&str, u16)> {
    let (host, port) = match s.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') && (!host.contains(':') || host.ends_with(']')) => (host, port.parse().ok()?),
        _ => (s, default),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    // It goes on to a proxy as part of a request, so it mustn't be anything but a name.
    let plain = host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_:".contains(&b));
    (plain && !host.is_empty()).then_some((host, port))
}

/// Whether the proxy that macOS uses runs in this VM: in a container or machine whose port is on the Mac's localhost.
fn runs_here(host: &str, port: u16) -> bool {
    let local = host == "localhost" || host.parse().is_ok_and(|ip: IpAddr| ip.is_loopback() || ip.is_unspecified());
    let machine = || machines::ports().as_array().is_some_and(|p| p.iter().any(|p| p["proto"] == "tcp" && p["port"] == port));
    if local { state::published("tcp", port).is_some() || machine() } else { is_inside(host) }
}

/// Where someone wants to go.
struct Target<'a> {
    scheme: &'a str,
    host: &'a str,
    port: u16,
    /// The server's address, if it's known.
    at: Option<SocketAddr>,
    /// A proxy has to pass on whatever comes, and isn't sent URLs.
    through: bool,
    /// It's a container or a machine that asks.
    contained: bool,
}

/// Opens a connection the way macOS would.
async fn open(t: &Target<'_>) -> std::result::Result<Way, String> {
    let (host, port) = (t.host, t.port);
    if t.at.is_none() && is_inside(host) {
        return connect_name(host, port).await.map(Way::Server);
    }
    let ask = async {
        let mut mac = mac::call(&format!("proxy {}://{}", t.scheme, with_port(host, port))).await?;
        Some((crate::read_line(&mut mac).await?, mac))
    };
    let (ways, mac) = ask.await.ok_or("the Mac didn't say how to get there")?;
    let (mut mac, mut failed) = (Some(mac), String::new());
    for way in ways.split(' ') {
        // With a `=`, the connection to the Mac leads there now.
        let (kind, proxy) = way.split_once(['=', ':']).unwrap_or((way, ""));
        let at = host_and_port(proxy, 0);
        // A proxy in a container would get its own connections back.
        let kind = if t.contained && at.is_some_and(|(h, p)| runs_here(h, p)) { "direct" } else { kind };
        let link = match (kind, at) {
            ("off", _) => Err(format!("the proxy {proxy} is set in macOS but isn't running")),
            ("http" | "socks", Some(_)) if way.contains('=') => mac.take().ok_or_else(String::new).and_then(|m| {
                let (near, far) = UnixStream::pair().map_err(|e| e.to_string())?;
                tokio::spawn(relay::tunnel(far, m, relay::at_once, relay::as_is));
                Ok(Box::new(near) as Link)
            }),
            ("http" | "socks", Some((h, p))) => connect_name(h, p).await.map_err(|e| format!("the proxy set in macOS can't be reached: {e}")),
            ("http" | "socks", None) => Err(format!("{proxy} isn't a proxy")),
            _ => match t.at {
                Some(at) => connect(at).await.map(|s| Box::new(s) as Link).map_err(|e| e.to_string()),
                None => connect_name(host, port).await,
            },
        };
        // Like a browser: only a proxy that can't be reached is left out. What one says is final.
        match link {
            Err(e) => failed = e,
            Ok(link) if kind == "http" && !t.through => return Ok(Way::Proxy(link)),
            Ok(mut link) => {
                let told = match kind {
                    "http" => tell_http(&mut link, host, port).await,
                    "socks" => tell_socks(&mut link, host, port).await,
                    _ => Ok(()),
                };
                return told.map(|_| Way::Server(link)).map_err(|e| format!("the proxy set in macOS: {e}"));
            }
        }
    }
    Err(failed)
}

async fn tell_http(proxy: &mut Link, host: &str, port: u16) -> Result<()> {
    let to = with_port(host, port);
    proxy.write_all(format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n\r\n").as_bytes()).await?;
    let mut head = Vec::new();
    // Not a byte more, because what follows is the server's.
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > MAX_HEAD {
            return Err(ErrorKind::InvalidData.into());
        }
        head.push(proxy.read_u8().await?);
    }
    let first = String::from_utf8_lossy(&head);
    let status = first.lines().next().and_then(|l| l.split_once(' ')).map_or("", |(_, s)| s);
    if status.starts_with('2') { Ok(()) } else { Err(Error::other(status.trim().to_string())) }
}

async fn tell_socks(proxy: &mut Link, host: &str, port: u16) -> Result<()> {
    proxy.write_all(&[5, 1, 0]).await?;
    let mut hello = [0; 2];
    proxy.read_exact(&mut hello).await?;
    if hello != [5, 0] {
        return Err(Error::other("it isn't a SOCKS 5 proxy, or it wants a password"));
    }
    let mut ask = vec![5, 1, 0];
    match host.parse() {
        Ok(IpAddr::V4(ip)) => ask.extend([&[1][..], &ip.octets()].concat()),
        Ok(IpAddr::V6(ip)) => ask.extend([&[4][..], &ip.octets()].concat()),
        Err(_) => ask.extend([&[3, u8::try_from(host.len()).map_err(Error::other)?][..], host.as_bytes()].concat()),
    }
    ask.extend(port.to_be_bytes());
    proxy.write_all(&ask).await?;
    let mut said = [0; 4];
    proxy.read_exact(&mut said).await?;
    if said[1] != 0 {
        let why = ["", "it failed", "it isn't allowed", "no way to that network", "no way to that server", "the server refused", "the server didn't answer"];
        return Err(Error::other(why.get(said[1] as usize).copied().unwrap_or("it can't do that")));
    }
    let address = match said[3] {
        1 => 4,
        4 => 16,
        _ => proxy.read_u8().await? as usize,
    };
    proxy.read_exact(&mut vec![0; address + 2]).await.map(drop)
}

// ---- From the client

fn end_of_head(data: &[u8]) -> Option<usize> {
    data.windows(4).position(|w| w == b"\r\n\r\n").map(|at| at + 4)
}

/// Reads on until `done` finds what it looks for.
async fn listen<T>(c: &mut TcpStream, said: &mut Vec<u8>, done: impl Fn(&[u8]) -> Option<T>) -> Option<T> {
    loop {
        if let Some(found) = done(said) {
            return Some(found);
        }
        if said.len() > MAX_HEAD || c.read_buf(said).await.ok()? == 0 {
            return None;
        }
    }
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).filter_map(|l| l.split_once(':')).find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
}

/// A request's head with another target. The connection ends after the answer, because what's asked next can be
/// for another server.
fn readdressed(head: &str, target: &str) -> String {
    let mut lines = head.trim_end().split("\r\n");
    let first: Vec<&str> = lines.next().unwrap_or("").split(' ').collect();
    let mut out = format!("{} {target} {}\r\n", first[0], first.last().unwrap_or(&"HTTP/1.1"));
    for l in lines {
        let name = l.split(':').next().unwrap_or("");
        if !["connection", "proxy-connection", "keep-alive"].iter().any(|n| name.eq_ignore_ascii_case(n)) {
            out += &format!("{l}\r\n");
        }
    }
    out + "Connection: close\r\n\r\n"
}

fn refusal(why: &str) -> Vec<u8> {
    let why: String = why.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    format!("HTTP/1.1 502 {why}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
}

async fn open_in_time(t: Target<'_>) -> std::result::Result<Way, String> {
    tokio::time::timeout(OPENING, open(&t)).await.unwrap_or_else(|_| Err(format!("{} didn't answer", t.host)))
}

async fn join(c: TcpStream, mut s: Link, first: &[u8]) -> Result<()> {
    s.write_all(first).await?;
    relay::relay(c, s, relay::at_once, relay::as_is).await
}

/// Someone who knows that this is a proxy.
async fn asked(mut c: TcpStream) -> Result<()> {
    let mut said = Vec::with_capacity(FIRST_READ);
    let Some(end) = listen(&mut c, &mut said, end_of_head).await else { return Ok(()) };
    let head = String::from_utf8_lossy(&said[..end]).into_owned();
    let (target, rest) = (head.split(' ').nth(1).unwrap_or(""), &said[end..]);
    let through = head.starts_with("CONNECT ");
    let (server, path) = target.strip_prefix("http://").map_or((target, "/"), |t| t.split_at(t.find('/').unwrap_or(t.len())));
    let Some((host, port)) = host_and_port(server, 80).filter(|_| through || target != server) else {
        return c.write_all(b"HTTP/1.1 400 This is a proxy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
    };
    let scheme = if through { "https" } else { "http" };
    match open_in_time(Target { scheme, host, port, at: None, through, contained: false }).await {
        Err(e) => c.write_all(&refusal(&e)).await,
        Ok(Way::Server(s) | Way::Proxy(s)) if through => {
            c.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await?;
            join(c, s, rest).await
        }
        Ok(Way::Server(s)) => join(c, s, &[readdressed(&head, if path.is_empty() { "/" } else { path }).as_bytes(), rest].concat()).await,
        Ok(Way::Proxy(s)) => join(c, s, &[readdressed(&head, target).as_bytes(), rest].concat()).await,
    }
}

/// Where a connection wanted to go before the firewall led it here.
fn destination(c: &TcpStream) -> Option<SocketAddr> {
    const SO_ORIGINAL_DST: libc::c_int = 80;
    let mut to: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of_val(&to) as u32;
    if unsafe { libc::getsockopt(c.as_raw_fd(), libc::SOL_IP, SO_ORIGINAL_DST, (&raw mut to).cast(), &mut size) } != 0 {
        return None;
    }
    let to = SocketAddrV4::new(Ipv4Addr::from(u32::from_be(to.sin_addr.s_addr)), u16::from_be(to.sin_port));
    // Someone who came here on their own.
    (to.to_string() != LED_HERE).then_some(to.into())
}

/// The name in what a TLS client says first. The inner `None` means that there isn't one.
fn name_in_hello(said: &[u8]) -> Option<Option<String>> {
    let mut hello = rustls::server::Acceptor::default();
    let mut left = said;
    while !left.is_empty() {
        if hello.read_tls(&mut left).is_err() {
            return Some(None);
        }
        match hello.accept() {
            Ok(Some(hello)) => return Some(hello.client_hello().server_name().map(String::from)),
            Ok(None) => {}
            Err(_) => return Some(None),
        }
    }
    None
}

/// Whether a client talks to a proxy. It has been told of one, so it doesn't need ours.
fn has_a_proxy(said: &[u8]) -> bool {
    let line = said.split(|b| *b == b'\r').next().unwrap_or_default();
    line.split(|b| *b == b' ').nth(1).is_some_and(|target| line.starts_with(b"CONNECT ") || target.starts_with(b"http://"))
}

/// Someone who thinks that this is a web server.
async fn led(mut c: TcpStream) -> Result<()> {
    static PLACES: Semaphore = Semaphore::const_new(MAX_LED);
    let (Some(to), Ok(_place)) = (destination(&c), PLACES.try_acquire()) else { return Ok(()) };
    let (mut said, port) = (Vec::with_capacity(FIRST_READ), to.port());
    let (mut end, mut head, mut name) = (0, None, None);
    if port == 80 {
        end = tokio::time::timeout(FIRST_WORDS, listen(&mut c, &mut said, end_of_head)).await.ok().flatten().unwrap_or(0);
        head = (end > 0).then(|| String::from_utf8_lossy(&said[..end]).into_owned());
        name = head.as_deref().and_then(|h| header(h, "host")).and_then(|h| host_and_port(h, 80)).map(|(h, _)| h.to_string());
    } else if let Ok(Some(found)) = tokio::time::timeout(FIRST_WORDS, listen(&mut c, &mut said, name_in_hello)).await {
        name = found;
    }
    if has_a_proxy(&said) {
        return join(c, Box::new(connect(to).await?), &said).await;
    }
    // A proxy can only be sent a plain request. Anything else it has to let through.
    let plain = |h: &String| h.split(' ').nth(1).is_some_and(|t| t.starts_with('/')) && header(h, "upgrade").is_none();
    let head = head.filter(|h| name.is_some() && plain(h));
    let host = name.unwrap_or_else(|| to.ip().to_string());
    let scheme = if port == 80 { "http" } else { "https" };
    // The VM itself comes with the address that it has on the way out.
    let contained = c.peer_addr().is_ok_and(|p| Some(p.ip()) != own_address(Ipv4Addr::new(1, 1, 1, 1)));
    match (open_in_time(Target { scheme, host: &host, port, at: Some(to), through: head.is_none(), contained }).await, head) {
        (Ok(Way::Proxy(s)), Some(head)) => {
            let path = head.split(' ').nth(1).unwrap_or("/");
            let first = readdressed(&head, &format!("http://{host}{path}"));
            join(c, s, &[first.as_bytes(), &said[end..]].concat()).await
        }
        (Ok(Way::Server(s) | Way::Proxy(s)), _) => join(c, s, &said).await,
        (Err(e), Some(_)) => c.write_all(&refusal(&e)).await,
        (Err(e), None) => {
            // The client only sees its connection end. It may well try again all the time.
            static LAST: Mutex<String> = Mutex::const_new(String::new());
            let mut last = LAST.lock().await;
            if *last != e {
                eprintln!("agent: a connection to {host} failed: {e}");
                *last = e;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[test]
    fn servers_have_a_host_and_a_port() {
        assert_eq!(host_and_port("a.com:8443", 80), Some(("a.com", 8443)));
        assert_eq!(host_and_port("a.com", 80), Some(("a.com", 80)));
        assert_eq!(host_and_port("[fd00::1]:443", 80), Some(("fd00::1", 443)));
        assert_eq!(host_and_port("[fd00::1]", 80), Some(("fd00::1", 80)));
        assert_eq!(host_and_port("fd00::1", 80), Some(("fd00::1", 80)));
        assert_eq!(host_and_port("a.com:x", 80), None);
        assert_eq!(host_and_port("a.com HTTP/1.1\rX: y", 80), None);
        assert_eq!(host_and_port(":80", 80), None);
        assert_eq!((with_port("fd00::1", 1), with_port("a.com", 2)), ("[fd00::1]:1".into(), "a.com:2".into()));
    }

    #[test]
    fn requests_get_another_target() {
        let head = "GET /a?b=c HTTP/1.1\r\nHost: a.com\r\nConnection: keep-alive\r\nProxy-Connection: keep-alive\r\nAccept: */*\r\n\r\n";
        assert_eq!(readdressed(head, "http://a.com/a?b=c"), "GET http://a.com/a?b=c HTTP/1.1\r\nHost: a.com\r\nAccept: */*\r\nConnection: close\r\n\r\n");
        assert_eq!((header(head, "host"), header(head, "upgrade")), (Some("a.com"), None));
        assert_eq!(refusal("a\r\nb"), b"HTTP/1.1 502 a  b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        assert!(has_a_proxy(b"CONNECT a.com:443 HTTP/1.1\r\n") && has_a_proxy(b"GET http://a.com/ HTTP/1.1\r\nHost: a.com\r\n"));
        assert!(!has_a_proxy(head.as_bytes()) && !has_a_proxy(b"\x16\x03\x01") && !has_a_proxy(b"SSH-2.0-x y\r\n") && !has_a_proxy(b""));
    }

    #[test]
    fn tls_clients_say_which_server_they_want() {
        let hello = |name: &str| {
            let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions().unwrap();
            let config = config.with_root_certificates(rustls::RootCertStore::empty()).with_no_client_auth();
            let mut c = rustls::ClientConnection::new(std::sync::Arc::new(config), name.to_string().try_into().unwrap()).unwrap();
            let mut out = Vec::new();
            c.write_tls(&mut out).unwrap();
            out
        };
        let said = hello("registry.corp");
        assert_eq!(name_in_hello(&said), Some(Some("registry.corp".into())));
        // It can come in pieces.
        assert!((0..said.len()).all(|n| name_in_hello(&said[..n]).is_none()));
        assert_eq!(name_in_hello(&hello("10.0.0.1")), Some(None));
        assert_eq!(name_in_hello(b"SSH-2.0-OpenSSH_9.9\r\n"), Some(None));
    }

    #[tokio::test]
    async fn proxies_are_told_where_to_go() {
        let (near, mut far) = duplex(4096);
        let t = tokio::spawn(async move { tell_http(&mut (Box::new(near) as Link), "a.com", 443).await });
        let mut ask = vec![0; 41];
        far.read_exact(&mut ask).await.unwrap();
        assert_eq!(ask, b"CONNECT a.com:443 HTTP/1.1\r\nHost: a.com:443".as_slice()[..41]);
        far.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nX: y\r\n\r\n").await.unwrap();
        assert_eq!(t.await.unwrap().unwrap_err().to_string(), "407 Proxy Authentication Required");

        let (near, mut far) = duplex(4096);
        let t = tokio::spawn(async move {
            let mut link = Box::new(near) as Link;
            tell_socks(&mut link, "a.com", 443).await.unwrap();
            link.read_u8().await.unwrap()
        });
        let mut ask = [0; 3];
        far.read_exact(&mut ask).await.unwrap();
        far.write_all(&[5, 0]).await.unwrap();
        let mut ask = [0; 12];
        far.read_exact(&mut ask).await.unwrap();
        assert_eq!(ask, *b"\x05\x01\x00\x03\x05a.com\x01\xbb");
        far.write_all(&[5, 0, 0, 1, 1, 2, 3, 4, 0, 80, b'!']).await.unwrap();
        assert_eq!(t.await.unwrap(), b'!', "what follows is the server's");
    }
}
