// Ports that containers publish and that another program on this Mac already has.
//
// In the VM such a port is free, so Docker would start the container, and whoever opens the port ends up at the
// other program. So before a container starts, its ports are tried here. If one is taken, the start fails and says
// who has it, like Docker does on Linux. A container that starts by itself runs without its port, and
// `firdock status` tells.
use crate::daemon::{docker_ask, docker_get};
use crate::vm::Vm;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::RawFd;
use std::sync::Mutex;
use std::time::Duration;

const MACOS_DNS: u16 = 53;
const MAX_CREATED: usize = 4096;
const MAX_BODY: usize = 1024 * 1024;
const WHO_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Port {
    pub proto: String,
    pub bind: IpAddr,
    pub port: u16,
    /// The container's own.
    pub inside: u16,
}

// macOS lets non-root bind ports below 1024 only on the wildcard address. For a loopback
// forward we bind there and drop every peer that isn't local, which needs no helper.
pub fn place(bind: IpAddr, port: u16) -> (SocketAddr, bool) {
    let wildcard = if bind.is_ipv4() { IpAddr::V4(Ipv4Addr::UNSPECIFIED) } else { IpAddr::V6(Ipv6Addr::UNSPECIFIED) };
    match bind.is_loopback() && port < 1024 {
        true => (SocketAddr::new(wildcard, port), true),
        false => (SocketAddr::new(bind, port), false),
    }
}

/// `localhost` may resolve to either family.
pub fn binds(ip: IpAddr) -> Vec<IpAddr> {
    match ip == IpAddr::V4(Ipv4Addr::LOCALHOST) {
        true => vec![ip, IpAddr::V6(Ipv6Addr::LOCALHOST)],
        false => vec![ip],
    }
}

impl Port {
    fn is_taken(&self) -> bool {
        // macOS answers there itself while a VM has a network. A DNS server in a container is still of use to
        // other containers, so it may start.
        if self.port == MACOS_DNS {
            return false;
        }
        let at = place(self.bind, self.port).0;
        let is_taken = |at: SocketAddr| {
            let r = if self.proto == "tcp" { std::net::TcpListener::bind(at).map(drop) } else { std::net::UdpSocket::bind(at).map(drop) };
            r.is_err_and(|e| e.kind() == ErrorKind::AddrInUse)
        };
        // macOS lets one program have a port on all addresses and another on localhost, and localhost leads there.
        let local = if at.is_ipv4() { IpAddr::V4(Ipv4Addr::LOCALHOST) } else { IpAddr::V6(Ipv6Addr::LOCALHOST) };
        is_taken(at) || (at.ip().is_unspecified() && is_taken(SocketAddr::new(local, self.port)))
    }
}

/// The program that has a port, if it's one of this user's: "postgres (process 812)".
pub async fn who_has(proto: &str, port: u16) -> String {
    let mut c = std::process::Command::new("/usr/sbin/lsof");
    c.args(["-nPw", "+c0", "-Fpc"]).arg(format!("-i{}:{port}", proto.to_uppercase()));
    if proto == "tcp" {
        c.arg("-sTCP:LISTEN");
    }
    let me = std::process::id().to_string();
    let out = tokio::task::spawn_blocking(move || c.stdin(std::process::Stdio::null()).output());
    let text = match tokio::time::timeout(WHO_TIMEOUT, out).await {
        Ok(Ok(Ok(out))) => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => String::new(),
    };
    owner(&text, &me).unwrap_or("another program".into())
}

/// What to say when a container runs whose port can't be opened here.
pub async fn not_reachable(proto: &str, port: u16, e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::AddrInUse if port == MACOS_DNS => "macOS uses port 53 itself while Firdock runs, so on this Mac it doesn't lead to your container. Other containers reach it.".into(),
        ErrorKind::AddrInUse => format!("Port {port} is in use on this Mac, by {}, so it doesn't lead to your container. It will as soon as the port is free.", who_has(proto, port).await),
        _ => format!("Port {port} can't be opened on this Mac, so it doesn't lead to your container: {}", crate::home::reason(e)),
    }
}

// "p812\ncpostgres\nf7\n", again for each process.
fn owner(lsof: &str, me: &str) -> Option<String> {
    let mut pid = "";
    for l in lsof.lines() {
        match l.split_at_checked(1)? {
            ("p", p) => pid = p,
            ("c", name) if pid != me => return Some(format!("{name} (process {pid})")),
            _ => {}
        }
    }
    None
}

/// The ports a container asks for, as `docker create` and `docker inspect` word them. Those that Docker picks aren't known yet.
fn published(container: &Value) -> Vec<Port> {
    let bindings = container["HostConfig"]["PortBindings"].as_object();
    let all = bindings.into_iter().flatten().flat_map(|(to, from)| from.as_array().into_iter().flatten().map(move |f| (to, f)));
    all.filter_map(|(to, f)| {
        let port = f["HostPort"].as_str()?.parse().ok().filter(|p| *p != 0)?;
        let ip = f["HostIp"].as_str().filter(|ip| !ip.is_empty()).map_or(Ok(IpAddr::V4(Ipv4Addr::LOCALHOST)), str::parse).ok()?;
        let (inside, proto) = to.split_once('/')?;
        let (inside, proto) = (inside.parse().ok()?, proto.to_string());
        Some(binds(ip).into_iter().map(move |bind| Port { proto: proto.clone(), bind, port, inside }))
    })
    .flatten()
    .filter(|p| p.proto == "tcp" || p.proto == "udp")
    .collect()
}

/// What a container asks for.
#[derive(Clone, Debug, Default, PartialEq)]
struct Wish {
    ports: Vec<Port>,
    /// `--rm`: it's to be removed also when it can't start.
    brief: bool,
}

impl Wish {
    fn of(container: &Value) -> Wish {
        Wish { ports: published(container), brief: container["HostConfig"]["AutoRemove"] == true }
    }
}

#[derive(Default)]
pub struct Ports {
    /// What containers made lately ask for, nothing for most, so that starting one needn't ask Docker first.
    created: Mutex<HashMap<String, Wish>>,
    /// What this daemon has open itself. Whether two containers want the same port is for Docker to say.
    pub ours: Mutex<HashSet<(String, u16)>>,
}

impl Ports {
    /// Why a container can't start now.
    pub async fn refusal(&self, vm: &Vm, container: &str) -> Option<String> {
        let known = self.created.lock().unwrap().get(container).cloned();
        let Wish { ports, brief } = match known {
            Some(w) => w,
            None => Wish::of(&docker_get(vm, &format!("/containers/{container}/json")).await?),
        };
        let taken = {
            let ours = self.ours.lock().unwrap();
            ports.into_iter().find(|p| !ours.contains(&(p.proto.clone(), p.port)) && p.is_taken())?
        };
        if brief {
            // As Docker does when a start fails. The docker command waits for it.
            let _ = docker_ask(vm, "DELETE", &format!("/containers/{container}?v=1")).await;
        }
        Some(format!(
            "port {0} is already in use on this Mac, by {1}, so the container can't have it (bind: address already in use). End that program, or publish the container on another port, like -p {2}:{3}",
            taken.port,
            who_has(&taken.proto, taken.port).await,
            taken.port.checked_add(1).unwrap_or(8080),
            taken.inside
        ))
    }
}

/// One connection to Docker, watched for containers that are created and started. Whatever it misses, `refusal` asks Docker.
#[derive(Default)]
pub struct Talk {
    body: Vec<u8>,
    left: usize,
    wish: Option<Wish>,
    answer: Vec<u8>,
}

impl Talk {
    /// Takes what the client sends. Returns the container it wants to start.
    pub fn asked(&mut self, data: &[u8]) -> Option<String> {
        if self.left > 0 {
            self.more(data);
            return None;
        }
        self.wish = None;
        // Most of what comes through here is no request at all, but files and output.
        if !data.starts_with(b"POST ") {
            return None;
        }
        let end = data.windows(4).position(|w| w == b"\r\n\r\n")?;
        let head = std::str::from_utf8(&data[5..end]).ok()?;
        let path = head.split([' ', '?']).next()?;
        let mut parts = path.split('/').skip(1).peekable();
        parts.next_if(|v| v.strip_prefix("v1.").is_some());
        match (parts.next()?, parts.next()?, parts.next()) {
            ("containers", "create", None) => {
                let length = head.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))?.1.trim().parse().ok());
                self.left = length.filter(|n| *n <= MAX_BODY).unwrap_or(0);
                self.more(&data[end + 4..]);
                None
            }
            ("containers", which, Some("start" | "restart")) => Some(which.to_string()),
            _ => None,
        }
    }

    fn more(&mut self, data: &[u8]) {
        self.body.extend(data);
        self.left = self.left.saturating_sub(data.len());
        if self.left == 0 {
            self.wish = serde_json::from_slice(&std::mem::take(&mut self.body)).ok().map(|v| Wish::of(&v));
            self.answer.clear();
        }
    }

    /// Takes what Docker answers.
    pub fn answered(&mut self, data: &[u8], ports: &Ports) {
        if self.wish.is_none() {
            return;
        }
        self.answer.extend(data);
        let text = String::from_utf8_lossy(&self.answer);
        let id = text.split_once("\"Id\":\"").and_then(|(_, t)| t.get(..64));
        if let (Some(id), Some(w)) = (id, id.and_then(|_| self.wish.take())) {
            let mut created = ports.created.lock().unwrap();
            if created.len() >= MAX_CREATED {
                created.clear();
            }
            created.insert(id.to_string(), w);
        } else if !self.answer.starts_with(b"HTTP/1.1 201") || self.answer.len() > MAX_BODY {
            self.wish = None;
        }
    }
}

/// Answers a request in Docker's place. The connection has to be closed after that.
pub fn answer(client: RawFd, text: &str) {
    let body = json!({"message": text}).to_string();
    let all = format!("HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    unsafe { libc::send(client, all.as_ptr().cast(), all.len(), 0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "ac6776c67a799763963e1024d05857ee31a940e116983d6d3837464e08dff91a";

    fn port(proto: &str, bind: &str, port: u16, inside: u16) -> Port {
        Port { proto: proto.into(), bind: bind.parse().unwrap(), port, inside }
    }

    #[test]
    fn ports_are_read_from_a_container() {
        let v = json!({"HostConfig": {"PortBindings": {
            "80/tcp": [{"HostIp": "", "HostPort": "8080"}, {"HostIp": "0.0.0.0", "HostPort": "80"}],
            "53/udp": [{"HostIp": "::", "HostPort": "5353"}],
            "81/tcp": [{"HostIp": "", "HostPort": ""}], "82/tcp": [{"HostPort": "8000-8010"}], "83/tcp": null
        }}});
        let mut p = published(&v);
        p.sort_by_key(|p| (p.port, p.bind));
        assert_eq!(p, [port("tcp", "0.0.0.0", 80, 80), port("udp", "::", 5353, 53), port("tcp", "127.0.0.1", 8080, 80), port("tcp", "::1", 8080, 80)]);
        assert!(published(&json!({"HostConfig": {}})).is_empty());
    }

    #[test]
    fn a_taken_port_is_noticed() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = port("tcp", "127.0.0.1", l.local_addr().unwrap().port(), 80);
        assert!(p.is_taken() && !Port { proto: "udp".into(), ..p.clone() }.is_taken());
        assert!(port("tcp", "0.0.0.0", p.port, 80).is_taken(), "localhost would lead to the other program");
        drop(l);
        assert!(!p.is_taken());
        assert_eq!(owner("p812\ncpostgres\nf7\nf8\n", "1").as_deref(), Some("postgres (process 812)"));
        assert_eq!(owner("p1\ncfirdock\nf7\n", "1"), None);
        assert_eq!(owner("", "1"), None);
    }

    #[test]
    fn creates_and_starts_are_seen_however_they_come() {
        let body = json!({"Image": "x", "HostConfig": {"AutoRemove": true, "PortBindings": {"80/tcp": [{"HostPort": "8080"}]}}}).to_string();
        let create = format!("POST /v1.47/containers/create?name=web HTTP/1.1\r\nHost: d\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        let answer = format!("HTTP/1.1 201 Created\r\n\r\n{{\"Id\":\"{ID}\",\"Warnings\":[]}}\n");
        let head = create.find("\r\n\r\n").unwrap() + 4;
        for cut in [head, head + 10, create.len()] {
            let (mut t, all) = (Talk::default(), Ports::default());
            assert_eq!(t.asked(&create.as_bytes()[..cut]), None);
            if cut < create.len() {
                assert_eq!(t.asked(&create.as_bytes()[cut..]), None);
            }
            t.answered(&answer.as_bytes()[..60], &all);
            t.answered(&answer.as_bytes()[60..], &all);
            assert_eq!(all.created.lock().unwrap()[ID], Wish { ports: vec![port("tcp", "127.0.0.1", 8080, 80), port("tcp", "::1", 8080, 80)], brief: true });
            // The same connection goes on.
            assert_eq!(t.asked(format!("POST /v1.47/containers/{ID}/start HTTP/1.1\r\nHost: d\r\n\r\n").as_bytes()).as_deref(), Some(ID));
        }
        let mut t = Talk::default();
        assert_eq!(t.asked(b"POST /containers/web/restart?t=1 HTTP/1.1\r\n\r\n").as_deref(), Some("web"));
        assert_eq!(t.asked(b"POST /v1.47/containers/web/stop HTTP/1.1\r\n\r\n"), None);
        assert_eq!(t.asked(b"GET /v1.47/containers/start/json HTTP/1.1\r\n\r\n"), None);
        assert_eq!(t.asked(b"\x00\x01 anything"), None);
        let (mut t, all) = (Talk::default(), Ports::default());
        t.asked(create.as_bytes());
        t.answered(b"HTTP/1.1 409 Conflict\r\n\r\n{\"message\":\"taken\"}", &all);
        assert!(t.wish.is_none() && all.created.lock().unwrap().is_empty());
    }
}
