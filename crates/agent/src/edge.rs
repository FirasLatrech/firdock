// Edge proxy on the VM's IP: routes *.firdock.local HTTP and HTTPS to containers by name.
use crate::dns::SUFFIX;
use rcgen::{CertificateParams, CidrSubnet, DnType, GeneralSubtree, IsCa, Issuer, KeyPair, NameConstraints};
use rustls::crypto::ring::sign::any_supported_type;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use serde_json::Value;
use std::net::IpAddr;
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use tokio::io::{copy_bidirectional, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

const CA_CERT: &str = "/data/firdock/ca-v2.pem";
const CA_KEY: &str = "/data/firdock/ca-v2.key";
// Port 80 and 443 on the VM's address redirect to these, leaving the real ports free for
// host-network containers and explicit 0.0.0.0 publishes.
pub const HTTP_PORT: u16 = 28080;
pub const HTTPS_PORT: u16 = 28443;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_CACHED_CERTS: usize = 256;
const CA_NAME: &str = "Firdock Local CA";
const PREFERRED_PORTS: [u16; 6] = [80, 8080, 3000, 8000, 5000, 4000];

#[derive(Clone)]
struct Route {
    ip: String,
    ports: Vec<u16>,
}

type Table = Arc<RwLock<HashMap<String, Route>>>;

static CA_PEM: OnceLock<String> = OnceLock::new();

pub fn ca_pem() -> String {
    CA_PEM.get().cloned().unwrap_or_default()
}

fn ordered_ports(mut ports: Vec<u16>) -> Vec<u16> {
    ports.sort_by_key(|p| (PREFERRED_PORTS.iter().position(|x| x == p).unwrap_or(99), *p));
    ports.dedup();
    if ports.is_empty() {
        ports.extend(PREFERRED_PORTS);
    }
    ports
}

fn build_table(containers: &[Value]) -> HashMap<String, Route> {
    let mut table = HashMap::new();
    for c in containers {
        let labels = &c["Labels"];
        let label = |k: &str| labels[k].as_str();
        // Host-network containers listen in the VM's own namespace.
        let host_network = c["HostConfig"]["NetworkMode"] == "host";
        let ip = c["NetworkSettings"]["Networks"].as_object().and_then(|n| {
            n.values().find_map(|v| v["IPAddress"].as_str().filter(|s| !s.is_empty()).map(String::from))
        });
        let Some(ip) = ip.or(host_network.then(|| "127.0.0.1".to_string())) else {
            continue;
        };
        let exposed: Vec<u16> = c["Ports"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["Type"] == "tcp")
            .filter_map(|p| p["PrivatePort"].as_u64().map(|v| v as u16))
            .collect();
        let ports = match label("dev.firdock.http-port").and_then(|p| p.parse().ok()) {
            Some(p) => vec![p],
            None => ordered_ports(exposed),
        };
        for (name, port) in domains(c) {
            table.insert(name.to_lowercase(), Route { ip: ip.clone(), ports: port.map_or(ports.clone(), |p| vec![p]) });
        }
    }
    table
}

/// The domains of a container, some with a port of their own.
pub fn domains(c: &Value) -> Vec<(String, Option<u16>)> {
    let label = |k: &str| c["Labels"][k].as_str();
    if label("com.docker.compose.oneoff") == Some("True") {
        return Vec::new();
    }
    let mut all = Vec::new();
    match (label("com.docker.compose.project"), label("com.docker.compose.service")) {
        (Some(project), Some(service)) => all.push((format!("{service}.{project}.{SUFFIX}"), None)),
        _ => all.extend(c["Names"][0].as_str().map(|name| (format!("{}.{SUFFIX}", name.trim_start_matches('/')), None))),
    }
    for d in label("dev.firdock.domains").unwrap_or("").split([',', '\n']).map(str::trim).filter(|d| !d.is_empty()) {
        match d.split_once('@') {
            Some((name, port)) => all.extend(port.parse().ok().map(|p| (name.to_string(), Some(p)))),
            None => all.push((d.to_string(), None)),
        }
    }
    all
}

// Exact match first, then wildcards from the most specific parent down.
fn lookup(table: &Table, host: &str) -> Option<Route> {
    let t = table.read().unwrap();
    if let Some(r) = t.get(host) {
        return Some(r.clone());
    }
    let mut rest = host;
    while let Some((_, parent)) = rest.split_once('.') {
        if let Some(r) = t.get(&format!("*.{parent}")) {
            return Some(r.clone());
        }
        rest = parent;
    }
    crate::machines::route(host, SUFFIX).map(|(ip, ports)| Route { ip, ports })
}

fn host_header(head: &[u8]) -> Option<String> {
    // The read may include body bytes, and headers needn't be UTF-8.
    let end = head.windows(4).position(|w| w == b"\r\n\r\n")?;
    let text = String::from_utf8_lossy(&head[..end]);
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case("host").then(|| v.trim().split(':').next().unwrap_or("").to_lowercase())
    })
}

fn path(head: &[u8]) -> &str {
    let target = head.split(|b| *b == b' ').nth(1).and_then(|t| std::str::from_utf8(t).ok()).unwrap_or("/");
    target.split('?').next().unwrap_or("/")
}

/// The request as the last one of its connection, because the next may have to go to another service.
fn last_request(head: &[u8]) -> Vec<u8> {
    let end = head.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(head.len());
    let text = String::from_utf8_lossy(&head[..end]);
    let is = |l: &str, name: &str| l.split_once(':').is_some_and(|(k, _)| k.eq_ignore_ascii_case(name));
    if text.lines().any(|l| is(l, "upgrade")) {
        return head.to_vec();
    }
    let kept: Vec<&str> = text.split("\r\n").filter(|l| !is(l, "connection")).collect();
    [kept.join("\r\n").as_bytes(), b"\r\nConnection: close", &head[end..]].concat()
}

async fn respond<S: AsyncWrite + Unpin>(s: &mut S, status: &str, body: &str) {
    let msg = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.write_all(msg.as_bytes()).await;
    let _ = s.shutdown().await;
}

// True if the port answers like an HTTP server, unlike a database or mail server that also accepts.
async fn speaks_http(ip: &str, port: u16) -> bool {
    let check = async {
        let mut s = TcpStream::connect((ip, port)).await.ok()?;
        s.write_all(b"HEAD / HTTP/1.0\r\n\r\n").await.ok()?;
        let mut buf = [0u8; 5];
        s.read_exact(&mut buf).await.ok()?;
        Some(&buf == b"HTTP/")
    };
    tokio::time::timeout(PROBE_TIMEOUT, check).await.ok().flatten().unwrap_or(false)
}

async fn choose_ports(route: &Route) -> Vec<u16> {
    if route.ports.len() > 1 {
        for p in &route.ports {
            if speaks_http(&route.ip, *p).await {
                return vec![*p];
            }
        }
    }
    route.ports.clone()
}

async fn proxy<S: AsyncRead + AsyncWrite + Unpin>(mut client: S, table: Table) {
    let mut head = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        if head.len() > 64 * 1024 {
            return;
        }
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, client.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => head.extend_from_slice(&buf[..n]),
            _ => return,
        }
    }
    let host = host_header(&head).unwrap_or_default();
    if host == SUFFIX {
        let mut names: Vec<String> = table.read().unwrap().keys().cloned().collect();
        for m in crate::machines::list().as_array().into_iter().flatten() {
            names.push(format!("{}.{SUFFIX}", m["name"].as_str().unwrap_or("")));
        }
        names.extend(crate::k8s::hosts());
        names.sort();
        return respond(&mut client, "200 OK", &(names.join("\n") + "\n")).await;
    }
    let route = lookup(&table, &host).or_else(|| {
        let way = crate::k8s::route(&host, path(&head))?;
        if way.mixed {
            head = last_request(&head);
        }
        Some(Route { ip: way.ip, ports: way.ports })
    });
    let Some(route) = route else {
        return respond(&mut client, "404 Not Found", &format!("No running container for {host}\n")).await;
    };
    for port in choose_ports(&route).await {
        let Ok(Ok(mut up)) = tokio::time::timeout(
            Duration::from_secs(2),
            TcpStream::connect((route.ip.as_str(), port)),
        )
        .await
        else {
            continue;
        };
        let _ = up.set_nodelay(true);
        if up.write_all(&head).await.is_ok() {
            let _ = copy_bidirectional(&mut client, &mut up).await;
        }
        return;
    }
    respond(&mut client, "502 Bad Gateway", &format!("{host} is not accepting connections\n")).await;
}

fn load_or_create_ca() -> (String, String) {
    if let (Ok(c), Ok(k)) = (std::fs::read_to_string(CA_CERT), std::fs::read_to_string(CA_KEY)) {
        return (c, k);
    }
    let mut p = CertificateParams::default();
    p.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    p.distinguished_name.push(DnType::CommonName, CA_NAME);
    // A leaked key can only ever mint certificates for local Firdock domains.
    p.name_constraints = Some(NameConstraints {
        permitted_subtrees: vec![GeneralSubtree::DnsName(SUFFIX.into())],
        excluded_subtrees: vec![
            GeneralSubtree::IpAddress(CidrSubnet::V4([0; 4], [0; 4])),
            GeneralSubtree::IpAddress(CidrSubnet::V6([0; 16], [0; 16])),
        ],
    });
    p.not_before = time::OffsetDateTime::now_utc() - time::Duration::days(1);
    p.not_after = time::OffsetDateTime::now_utc() + time::Duration::days(3650);
    let key = KeyPair::generate().expect("generate CA key");
    let cert = p.self_signed(&key).expect("sign CA");
    let _ = std::fs::create_dir_all("/data/firdock");
    let (c, k) = (cert.pem(), key.serialize_pem());
    let _ = std::fs::write(CA_CERT, &c);
    let _ = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(CA_KEY).and_then(|mut f| f.write_all(k.as_bytes()));
    (c, k)
}

struct Certs {
    table: Table,
    ca_key: String,
    cache: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl std::fmt::Debug for Certs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Certs")
    }
}

impl Certs {
    fn issue(&self, host: &str) -> Option<Arc<CertifiedKey>> {
        if let Some(c) = self.cache.lock().unwrap().get(host) {
            return Some(c.clone());
        }
        let ca_key = KeyPair::from_pem(&self.ca_key).ok()?;
        let mut ca = CertificateParams::default();
        ca.distinguished_name.push(DnType::CommonName, CA_NAME);
        let issuer = Issuer::new(ca, ca_key);
        let mut p = CertificateParams::new(vec![host.to_string()]).ok()?;
        p.distinguished_name.push(DnType::CommonName, host);
        p.not_before = time::OffsetDateTime::now_utc() - time::Duration::days(1);
        p.not_after = time::OffsetDateTime::now_utc() + time::Duration::days(365);
        let key = KeyPair::generate().ok()?;
        let cert = p.signed_by(&key, &issuer).ok()?;
        let der = PrivateKeyDer::try_from(key.serialize_der()).ok()?;
        let signer = any_supported_type(&der).ok()?;
        let chain = vec![CertificateDer::from(cert.der().to_vec())];
        let ck = Arc::new(CertifiedKey::new(chain, signer));
        let mut cache = self.cache.lock().unwrap();
        if cache.len() >= MAX_CACHED_CERTS {
            cache.clear();
        }
        cache.insert(host.to_string(), ck.clone());
        Some(ck)
    }
}

impl ResolvesServerCert for Certs {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = hello.server_name()?.to_lowercase();
        // Only real routes get a certificate, so random names can't burn CPU and memory.
        let known = name == SUFFIX || lookup(&self.table, &name).is_some() || crate::k8s::serves(&name);
        known.then(|| self.issue(&name)).flatten()
    }
}

pub async fn run() {
    let (ca_cert, ca_key) = load_or_create_ca();
    CA_PEM.set(ca_cert.clone()).ok();
    let table: Table = Default::default();
    crate::ports::open().await;
    let t = table.clone();
    tokio::spawn(crate::state::watch_docker(move |containers| *t.write().unwrap() = build_table(containers)));

    let certs = Arc::new(Certs { table: table.clone(), ca_key, cache: Default::default() });
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_no_client_auth()
        .with_cert_resolver(certs);
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));

    let t = table.clone();
    tokio::spawn(async move {
        let http = bind_retry(HTTP_PORT).await;
        loop {
            let (s, peer) = match http.accept().await {
                Ok(c) => c,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            if allowed(peer.ip()) {
                tokio::spawn(proxy(s, t.clone()));
            }
        }
    });
    let https = bind_retry(HTTPS_PORT).await;
    loop {
        let (s, peer) = match https.accept().await {
            Ok(c) => c,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if !allowed(peer.ip()) {
            continue;
        }
        let (acceptor, t) = (acceptor.clone(), table.clone());
        tokio::spawn(async move {
            if let Ok(Ok(tls)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(s)).await {
                proxy(tls, t).await;
            }
        });
    }
}

async fn bind_retry(port: u16) -> TcpListener {
    loop {
        match TcpListener::bind(("0.0.0.0", port)).await {
            Ok(l) => return l,
            Err(e) => {
                eprintln!("agent: can't bind edge port {port}: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

// Other VMs share the Mac's virtual network. Only the Mac itself (the gateway) and this VM's own
// containers may use domains, or a peer could reach unpublished services. Whoever comes from further away has been
// turned back by the firewall already (ports.rs), which knows on which side they knocked.
fn allowed(peer: IpAddr) -> bool {
    let IpAddr::V4(p) = peer.to_canonical() else { return true };
    let Some(ip) = crate::address::current() else { return false };
    let (a, b) = (p.octets(), ip.octets());
    a[..3] != b[..3] || a[3] == 1 || p == ip
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_add_domains() {
        let c = serde_json::json!({"Names": ["/Web"], "Labels": {"dev.firdock.domains": "a.firdock.local, *.b.firdock.local,\nc.firdock.local@8080,d@x"}});
        let all: Vec<_> = domains(&c).into_iter().map(|(d, p)| format!("{d} {}", p.unwrap_or(0))).collect();
        assert_eq!(all, ["Web.firdock.local 0", "a.firdock.local 0", "*.b.firdock.local 0", "c.firdock.local 8080"]);
        let service = serde_json::json!({"Names": ["/shop-db-1"], "Labels": {"com.docker.compose.project": "shop", "com.docker.compose.service": "db"}});
        assert_eq!(domains(&service), [("db.shop.firdock.local".to_string(), None)]);
        assert!(domains(&serde_json::json!({"Names": ["/x"], "Labels": {"com.docker.compose.oneoff": "True"}})).is_empty());
    }

    #[test]
    fn a_request_can_become_the_last_one() {
        let head = b"GET /a?b=/c HTTP/1.1\r\nHost: x\r\nConnection: keep-alive\r\n\r\nbody";
        assert_eq!(path(head), "/a");
        assert_eq!(last_request(head), b"GET /a?b=/c HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\nbody");
        let socket = b"GET / HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
        assert_eq!(last_request(socket), socket);
    }
}
