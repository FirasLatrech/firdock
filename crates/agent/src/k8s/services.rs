// What the cluster's services are called, which of their ports show up on the Mac, and where Ingress leads.
//
// Other clusters have pods for each of these jobs (CoreDNS, a load balancer, an ingress controller), of 25 to
// 100 MB each. The agent answers names and proxies web requests anyway, and only needs to know what there is.
use super::api::Objects;
use crate::edge::{HTTPS_PORT, HTTP_PORT};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::sync::{LazyLock, RwLock};

/// The IngressClass that means this.
pub const CLASS: &str = "firdock";
const ZONE: &str = "cluster.local";
const WEB: &str = "k8s.firdock.local";
// Of the DNS specification for Kubernetes.
const SCHEMA: &str = "1.1.0";
const TTL: u8 = 5;

const A: u16 = 1;
const CNAME: u16 = 5;
const PTR: u16 = 12;
const TXT: u16 = 16;
const SRV: u16 = 33;
const OPT: u16 = 41;

#[derive(Clone, Debug, PartialEq)]
struct Port {
    name: String,
    proto: String,
    port: u16,
    node: u16,
}

#[derive(Default)]
struct Service {
    /// None if it's headless, and its name stands for its pods.
    ip: Option<Ipv4Addr>,
    ports: Vec<Port>,
    balancer: bool,
    /// It's only another name for something outside.
    alias: Option<String>,
}

struct Endpoint {
    ip: Ipv4Addr,
    host: String,
}

struct Rule {
    /// Empty for every host.
    host: String,
    path: String,
    exact: bool,
    /// "namespace/name", and the port's number or name.
    service: String,
    port: Value,
    default: bool,
}

/// Where a web request goes.
#[derive(Debug, PartialEq)]
pub struct Way {
    pub ip: String,
    pub ports: Vec<u16>,
    /// The next request on the same connection may have to go elsewhere.
    pub mixed: bool,
}

#[derive(Default)]
struct Tables {
    services: BTreeMap<String, Service>,
    endpoints: BTreeMap<String, Vec<Endpoint>>,
    rules: Vec<Rule>,
    /// Which of these three have been told, a bit each.
    known: u8,
}

static TABLES: LazyLock<RwLock<Tables>> = LazyLock::new(Default::default);

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_lowercase()
}

fn ports(v: &Value) -> Vec<Port> {
    let one = |p: &Value| Some(Port { name: text(&p["name"]), proto: text(&p["protocol"]), port: p["port"].as_u64()? as u16, node: p["nodePort"].as_u64().unwrap_or(0) as u16 });
    v.as_array().into_iter().flatten().filter_map(one).collect()
}

fn service(o: &Value) -> Service {
    let s = &o["spec"];
    Service {
        ip: s["clusterIP"].as_str().and_then(|ip| ip.parse().ok()),
        ports: ports(&s["ports"]),
        balancer: s["type"] == "LoadBalancer",
        alias: s["externalName"].as_str().map(str::to_lowercase),
    }
}

fn endpoints(slices: &Objects) -> BTreeMap<String, Vec<Endpoint>> {
    let mut out: BTreeMap<String, Vec<Endpoint>> = BTreeMap::new();
    for s in slices.values() {
        let m = &s["metadata"];
        let key = format!("{}/{}", text(&m["namespace"]), text(&m["labels"]["kubernetes.io/service-name"]));
        let ready = s["endpoints"].as_array().into_iter().flatten().filter(|e| e["conditions"]["ready"] != false);
        let one = |e: &Value| Some(Endpoint { ip: e["addresses"][0].as_str()?.parse().ok()?, host: text(&e["hostname"]) });
        out.entry(key).or_default().extend(ready.filter_map(one));
    }
    out
}

fn ours(ingress: &Value) -> bool {
    let class = ingress["spec"]["ingressClassName"].as_str().or(ingress["metadata"]["annotations"]["kubernetes.io/ingress.class"].as_str());
    class.is_none_or(|c| c == CLASS)
}

fn rules(ingresses: &Objects) -> Vec<Rule> {
    let mut out = Vec::new();
    for i in ingresses.values().filter(|i| ours(i)) {
        let mut add = |host: &Value, path: &Value, backend: &Value, default: bool| {
            let s = &backend["service"];
            let port = if s["port"]["number"].is_u64() { &s["port"]["number"] } else { &s["port"]["name"] };
            let service = format!("{}/{}", text(&i["metadata"]["namespace"]), text(&s["name"]));
            out.push(Rule { host: text(host), path: path["path"].as_str().unwrap_or("/").into(), exact: path["pathType"] == "Exact", service, port: port.clone(), default });
        };
        for r in i["spec"]["rules"].as_array().into_iter().flatten() {
            for p in r["http"]["paths"].as_array().into_iter().flatten() {
                add(&r["host"], p, &p["backend"], false);
            }
        }
        if i["spec"]["defaultBackend"].is_object() {
            add(&Value::Null, &Value::Null, &i["spec"]["defaultBackend"], true);
        }
    }
    out
}

pub fn set_services(all: &Objects) {
    let mut t = TABLES.write().unwrap();
    t.services = all.iter().map(|(k, o)| (k.clone(), service(o))).collect();
    t.known |= 1;
}

pub fn set_endpoints(all: &Objects) {
    let mut t = TABLES.write().unwrap();
    t.endpoints = endpoints(all);
    t.known |= 2;
}

pub fn set_ingresses(all: &Objects) {
    let mut t = TABLES.write().unwrap();
    t.rules = rules(all);
    t.known |= 4;
}

/// Whether everything is known, so that a name which isn't there doesn't exist.
pub fn complete() -> bool {
    TABLES.read().unwrap().known == 7
}

pub fn clear() {
    *TABLES.write().unwrap() = Tables::default();
}

/// Services and Ingresses that wait to be told where they can be reached, as paths in the API. Until then tools
/// that wait for them, like Helm, do too.
pub fn unannounced(kind: &str, all: &Objects) -> Vec<String> {
    let waits = |o: &Value| o["status"]["loadBalancer"]["ingress"].as_array().is_none_or(Vec::is_empty) && if kind == "services" { o["spec"]["type"] == "LoadBalancer" && o["spec"]["loadBalancerClass"].is_null() } else { ours(o) };
    all.iter().filter(|(_, o)| waits(o)).filter_map(|(key, _)| key.split_once('/')).map(|(space, name)| format!("namespaces/{space}/{kind}/{name}/status")).collect()
}

impl Rule {
    /// How exactly it's meant for this host, if at all.
    fn on(&self, host: &str) -> Option<i32> {
        match self.host.strip_prefix('*') {
            _ if self.default => Some(0),
            _ if self.host.is_empty() => Some(1),
            Some(parent) => host.strip_suffix(parent).filter(|h| !h.is_empty() && !h.contains('.')).map(|_| 2),
            None => (self.host == host).then_some(3),
        }
    }

    fn under(&self, path: &str) -> bool {
        path == self.path || (!self.exact && path.strip_prefix(self.path.trim_end_matches('/')).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
    }
}

impl Tables {
    /// Ports on the Mac, each with where it leads to in the VM. Of two for the same port the first one gets it.
    fn on_mac(&self) -> BTreeMap<(String, u16), String> {
        let mut out = BTreeMap::new();
        let all = || self.services.values().filter_map(|s| Some((s, s.ip?))).flat_map(|(s, ip)| s.ports.iter().map(move |p| (s, ip, p)));
        for (_, ip, p) in all().filter(|(s, ..)| s.balancer) {
            out.entry((p.proto.clone(), p.port)).or_insert(format!("{ip}:{}", p.port));
        }
        for (_, ip, p) in all().filter(|(.., p)| p.node > 0) {
            out.entry((p.proto.clone(), p.node)).or_insert(format!("{ip}:{}", p.port));
        }
        if !self.rules.is_empty() {
            out.entry(("tcp".into(), 80)).or_insert(format!("127.0.0.1:{HTTP_PORT}"));
            out.entry(("tcp".into(), 443)).or_insert(format!("127.0.0.1:{HTTPS_PORT}"));
        }
        out
    }

    fn way(&self, service: &str, port: &Value) -> Option<Way> {
        let s = self.services.get(service)?;
        let ip = s.ip.or_else(|| Some(self.endpoints.get(service)?.first()?.ip))?;
        let all = || s.ports.iter().filter(|p| p.proto == "tcp");
        let ports = match port {
            Value::Null => all().map(|p| p.port).collect(),
            _ => vec![all().find(|p| *port == p.port || *port == p.name.as_str())?.port],
        };
        Some(Way { ip: ip.to_string(), ports, mixed: false })
    }

    fn route(&self, host: &str, path: &str) -> Option<Way> {
        // The most exact host first, then the most exact path.
        let hosts: Vec<(i32, &Rule)> = self.rules.iter().filter_map(|r| Some((r.on(host)?, r))).collect();
        if let Some((_, r)) = hosts.iter().filter(|(_, r)| r.under(path)).max_by_key(|(rank, r)| (*rank, r.exact, r.path.len())) {
            let mixed = hosts.iter().any(|(_, other)| (&other.service, &other.port) != (&r.service, &r.port));
            return self.way(&r.service, &r.port).map(|w| Way { mixed, ..w });
        }
        let (name, space) = host.strip_suffix(WEB)?.strip_suffix('.')?.rsplit_once('.').unwrap_or_default();
        self.way(&format!("{space}/{name}"), &Value::Null).or_else(|| {
            // Someone's own ingress controller gets all the names that are left.
            let web = |s: &Service| s.balancer && s.ports.iter().any(|p| p.port == 80);
            self.way(self.services.iter().find(|(_, s)| web(s))?.0, &json!(80))
        })
    }

    /// What there is under a name. None if there's no such name.
    fn find(&self, name: &str) -> Option<Vec<Record>> {
        if let Some(ip) = reversed(name) {
            let of = |(key, s): (&String, &Service)| (s.ip == Some(ip)).then(|| full(key));
            let pod = || self.endpoints.iter().find_map(|(key, e)| e.iter().find(|e| e.ip == ip && !e.host.is_empty()).map(|e| format!("{}.{}", e.host, full(key))));
            return Some(vec![Record::Name(PTR, self.services.iter().find_map(of).or_else(pod)?)]);
        }
        let rest = name.strip_suffix(ZONE)?.trim_end_matches('.');
        let labels: Vec<&str> = rest.rsplit('.').collect();
        match labels[..] {
            [""] | ["svc" | "pod"] => Some(vec![]),
            ["dns-version"] => Some(vec![Record::Text(SCHEMA)]),
            ["svc", space] => self.services.keys().any(|k| k.split_once('/').is_some_and(|(s, _)| s == space)).then(Vec::new),
            ["pod", _, ip] => Some(vec![Record::A(dashed(ip)?)]),
            ["svc", space, name, ref more @ ..] => {
                let key = format!("{space}/{name}");
                let s = self.services.get(&key)?;
                let pods = || self.endpoints.get(&key).into_iter().flatten();
                match (more, s.ip, &s.alias) {
                    ([], _, Some(alias)) => Some(vec![Record::Name(CNAME, alias.clone())]),
                    ([], Some(ip), _) => Some(std::iter::once(Record::A(ip)).chain(s.ports.iter().map(|p| Record::Srv(p.port, full(&key)))).collect()),
                    // A headless service without pods has no name, so whoever waits for one asks again.
                    ([], None, _) => Some(pods().map(|e| Record::A(e.ip)).collect::<Vec<_>>()).filter(|r| !r.is_empty()),
                    ([proto, port], ip, _) if proto.starts_with('_') => {
                        let p = s.ports.iter().find(|p| port[1..] == p.name && proto[1..] == p.proto)?;
                        let each = |e: &Endpoint| Record::Srv(p.port, format!("{}.{}", e.name(), full(&key)));
                        Some(if ip.is_some() { vec![Record::Srv(p.port, full(&key))] } else { pods().map(each).collect() })
                    }
                    ([host], ..) => Some(pods().filter(|e| e.name() == *host || Some(e.ip) == dashed(host)).map(|e| Record::A(e.ip)).collect::<Vec<_>>()).filter(|r| !r.is_empty()),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

impl Endpoint {
    fn name(&self) -> String {
        if self.host.is_empty() { self.ip.to_string().replace('.', "-") } else { self.host.clone() }
    }
}

fn full(key: &str) -> String {
    let (space, name) = key.split_once('/').unwrap_or_default();
    format!("{name}.{space}.svc.{ZONE}")
}

fn dashed(ip: &str) -> Option<Ipv4Addr> {
    ip.replace('-', ".").parse().ok()
}

/// The address in "4.3.2.1.in-addr.arpa", if it's one the cluster gives out.
fn reversed(name: &str) -> Option<Ipv4Addr> {
    let ip: Ipv4Addr = name.strip_suffix(".in-addr.arpa")?.parse().ok()?;
    let [d, c, b, a] = ip.octets();
    (a == 10 && (b == 42 || b == 43)).then_some(Ipv4Addr::new(a, b, c, d))
}

#[derive(Debug, PartialEq)]
enum Record {
    A(Ipv4Addr),
    /// Another name, as CNAME or PTR.
    Name(u16, String),
    Srv(u16, String),
    Text(&'static str),
}

fn encoded(name: &str) -> Vec<u8> {
    name.split('.').flat_map(|l| std::iter::once(l.len() as u8).chain(l.bytes())).chain([0]).collect()
}

impl Record {
    fn data(&self) -> (u16, Vec<u8>) {
        match self {
            Record::A(ip) => (A, ip.octets().to_vec()),
            Record::Name(kind, name) => (*kind, encoded(name)),
            // Priority and weight are the same for all.
            Record::Srv(port, name) => (SRV, [&[0, 0, 0, 100][..], &port.to_be_bytes(), &encoded(name)].concat()),
            Record::Text(t) => (TXT, std::iter::once(t.len() as u8).chain(t.bytes()).collect()),
        }
    }
}

/// How much a client takes in one datagram: 512 bytes, or what it says in an OPT record at the end.
fn room(q: &[u8], end: usize) -> usize {
    match q.get(end..end + 5) {
        Some(o) if q[11] > 0 && o[0] == 0 && u16::from_be_bytes([o[1], o[2]]) == OPT => u16::from_be_bytes([o[3], o[4]]).clamp(512, 1400).into(),
        _ => 512,
    }
}

fn reply(q: &[u8], end: usize, qtype: u16, found: Option<Vec<Record>>, room: usize) -> Vec<u8> {
    let mut r = q[..end].to_vec();
    r[2] = 0x85 | (q[2] & 1);
    r[3] = if found.is_some() { 0x80 } else { 0x83 };
    r[6..12].fill(0);
    r[5] = 1;
    for (kind, data) in found.iter().flatten().map(Record::data).filter(|(k, _)| *k == qtype || *k == CNAME) {
        if r.len() + 12 + data.len() > room {
            // The client asks again over TCP.
            r[2] |= 2;
            break;
        }
        let n = (data.len() as u16).to_be_bytes();
        r.extend([0xc0, 0x0c, 0, kind as u8, 0, 1, 0, 0, 0, TTL, n[0], n[1]]);
        r.extend(data);
        r[7] += 1;
    }
    r
}

pub fn is_name(name: &str) -> bool {
    name == ZONE || name.ends_with(".cluster.local") || reversed(name).is_some()
}

/// The answer to a DNS query for one of the cluster's names.
pub fn answer(q: &[u8], name: &str, end: usize, qtype: u16, tcp: bool) -> Vec<u8> {
    reply(q, end, qtype, TABLES.read().unwrap().find(name), if tcp { 16 * 1024 } else { room(q, end) })
}

pub fn route(host: &str, path: &str) -> Option<Way> {
    TABLES.read().unwrap().route(host, path)
}

pub fn hosts_match(host: &str) -> bool {
    let t = TABLES.read().unwrap();
    t.rules.iter().any(|r| r.on(host).is_some()) || t.route(host, "/").is_some()
}

/// The ports a container of a pod has on the node. The kubelet notes them down with the container.
pub fn host_ports(container: &Value) -> Vec<Value> {
    let noted = container["Labels"]["annotation.io.kubernetes.container.ports"].as_str().and_then(|p| serde_json::from_str::<Value>(p).ok());
    let one = |p: &Value| {
        let port = p["hostPort"].as_u64().filter(|p| *p > 0)?;
        Some(json!({"proto": text(&p["protocol"]), "port": port, "to": format!("{}:{port}", super::API.ip())}))
    };
    noted.as_ref().and_then(Value::as_array).into_iter().flatten().filter_map(one).collect()
}

/// Names that lead to the cluster, for the list of all domains.
pub fn hosts() -> Vec<String> {
    let t = TABLES.read().unwrap();
    let web = t.services.iter().filter(|(_, s)| s.ip.is_some()).filter_map(|(k, _)| k.split_once('/')).map(|(space, name)| format!("{name}.{space}.{WEB}"));
    web.chain(t.rules.iter().filter(|r| r.host.ends_with(".firdock.local")).map(|r| r.host.clone())).collect()
}

/// Ports to open on the Mac, and where they lead to in the VM.
pub fn on_mac() -> Vec<Value> {
    TABLES.read().unwrap().on_mac().into_iter().map(|((proto, port), to)| json!({"proto": proto, "port": port, "to": to})).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn objects(all: Vec<Value>) -> Objects {
        all.into_iter().map(|o| (format!("{}/{}", o["metadata"]["namespace"].as_str().unwrap(), o["metadata"]["name"].as_str().unwrap()), o)).collect()
    }

    fn object(name: &str, rest: Value) -> Value {
        let mut o = rest;
        o["metadata"]["name"] = name.into();
        o["metadata"]["namespace"] = "shop".into();
        o
    }

    fn cluster() -> Tables {
        let path = |p: &str, kind: &str, to: &str, port: Value| json!({"path": p, "pathType": kind, "backend": {"service": {"name": to, "port": port}}});
        let services = objects(vec![
            object("web", json!({"spec": {"type": "LoadBalancer", "clusterIP": "10.43.0.7", "ports": [{"name": "http", "protocol": "TCP", "port": 8080, "nodePort": 30080}]}})),
            object("api", json!({"spec": {"type": "NodePort", "clusterIP": "10.43.0.8", "ports": [{"protocol": "TCP", "port": 80, "nodePort": 30081}, {"name": "dns", "protocol": "UDP", "port": 53, "nodePort": 30053}]}})),
            object("db", json!({"spec": {"type": "ClusterIP", "clusterIP": "None", "ports": [{"name": "pg", "protocol": "TCP", "port": 5432}]}})),
            object("empty", json!({"spec": {"type": "ClusterIP", "clusterIP": "None"}})),
            object("out", json!({"spec": {"type": "ExternalName", "externalName": "Example.com"}})),
        ]);
        let slices = objects(vec![object("db-x1", json!({"metadata": {"labels": {"kubernetes.io/service-name": "db"}}, "endpoints": [
            {"addresses": ["10.42.0.5"], "hostname": "db-0", "conditions": {"ready": true}},
            {"addresses": ["10.42.0.6"], "conditions": {}},
            {"addresses": ["10.42.0.9"], "conditions": {"ready": false}}]}))]);
        let ingresses = objects(vec![
            object("one", json!({"spec": {"ingressClassName": "firdock", "rules": [
                {"host": "shop.k8s.firdock.local", "http": {"paths": [path("/", "Prefix", "web", json!({"name": "http"})), path("/api/", "Prefix", "api", json!({"number": 80})), path("/api/v2", "Exact", "db", json!({"number": 5432}))]}},
                {"host": "*.shop.localhost", "http": {"paths": [path("/", "Prefix", "web", json!({"number": 8080}))]}}]}})),
            object("other", json!({"spec": {"ingressClassName": "nginx", "rules": [{"host": "x", "http": {"paths": [path("/", "Prefix", "web", json!({"number": 8080}))]}}]}})),
        ]);
        Tables { services: services.iter().map(|(k, o)| (k.clone(), service(o))).collect(), endpoints: endpoints(&slices), rules: rules(&ingresses), known: 7 }
    }

    #[test]
    fn names_follow_the_specification() {
        let t = cluster();
        let ip = |s: &str| Record::A(s.parse().unwrap());
        assert_eq!(t.find("web.shop.svc.cluster.local"), Some(vec![ip("10.43.0.7"), Record::Srv(8080, "web.shop.svc.cluster.local".into())]));
        assert_eq!(t.find("_http._tcp.web.shop.svc.cluster.local"), Some(vec![Record::Srv(8080, "web.shop.svc.cluster.local".into())]));
        assert_eq!(t.find("db.shop.svc.cluster.local"), Some(vec![ip("10.42.0.5"), ip("10.42.0.6")]), "only pods that are ready");
        assert_eq!(t.find("db-0.db.shop.svc.cluster.local"), Some(vec![ip("10.42.0.5")]));
        assert_eq!(t.find("10-42-0-6.db.shop.svc.cluster.local"), Some(vec![ip("10.42.0.6")]));
        assert_eq!(t.find("_pg._tcp.db.shop.svc.cluster.local").unwrap()[1], Record::Srv(5432, "10-42-0-6.db.shop.svc.cluster.local".into()));
        assert_eq!(t.find("out.shop.svc.cluster.local"), Some(vec![Record::Name(CNAME, "example.com".into())]));
        assert_eq!(t.find("10-42-0-77.shop.pod.cluster.local"), Some(vec![ip("10.42.0.77")]));
        assert_eq!(t.find("7.0.43.10.in-addr.arpa"), Some(vec![Record::Name(PTR, "web.shop.svc.cluster.local".into())]));
        assert_eq!(t.find("5.0.42.10.in-addr.arpa"), Some(vec![Record::Name(PTR, "db-0.db.shop.svc.cluster.local".into())]));
        assert_eq!(t.find("dns-version.cluster.local"), Some(vec![Record::Text("1.1.0")]));
        for there in ["cluster.local", "svc.cluster.local", "shop.svc.cluster.local"] {
            assert_eq!(t.find(there), Some(vec![]), "{there}");
        }
        for not in ["example.com.svc.cluster.local", "example.com.cluster.local", "web.svc.cluster.local", "nobody.shop.svc.cluster.local", "db-1.db.shop.svc.cluster.local", "empty.shop.svc.cluster.local", "x.web.shop.svc.cluster.local", "_x._tcp.web.shop.svc.cluster.local", "1.0.42.10.in-addr.arpa"] {
            assert_eq!(t.find(not), None, "{not}");
        }
        assert!(is_name("a.cluster.local") && !is_name("mycluster.local") && !is_name("1.1.168.192.in-addr.arpa"));
    }

    fn query(name: &str, qtype: u8, extra: &[u8]) -> (Vec<u8>, usize) {
        let mut q = vec![0xab, 0xcd, 1, 0, 0, 1, 0, 0, 0, 0, 0, u8::from(!extra.is_empty())];
        q.extend(encoded(name));
        q.extend([0, qtype, 0, 1]);
        let end = q.len();
        q.extend(extra);
        (q, end)
    }

    #[test]
    fn answers_are_what_resolvers_expect() {
        let t = cluster();
        let ask = |name: &str, qtype: u8| {
            let (q, end) = query(name, qtype, &[]);
            let r = reply(&q, end, qtype.into(), t.find(name), room(&q, end));
            assert_eq!((&r[..2], &r[12..end]), (&q[..2], &q[12..end]));
            (r[3] & 15, r[7], r[end..].to_vec())
        };
        assert_eq!(ask("web.shop.svc.cluster.local", 1), (0, 1, vec![0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 5, 0, 4, 10, 43, 0, 7]));
        assert_eq!(ask("web.shop.svc.cluster.local", 28), (0, 0, vec![]), "no IPv6 address, but the name is there");
        assert_eq!(ask("nobody.shop.svc.cluster.local", 1), (3, 0, vec![]));
        assert_eq!(ask("out.shop.svc.cluster.local", 1).1, 1);
        assert_eq!(ask("dns-version.cluster.local", 16).2[12..], *b"\x051.1.0");
        // More pods than fit.
        let many = || Some((0..60).map(|i| Record::A(Ipv4Addr::new(10, 42, 0, i))).collect());
        let (q, end) = query("db.shop.svc.cluster.local", 1, &[]);
        let r = reply(&q, end, 1, many(), room(&q, end));
        assert!(r.len() <= 512 && r[2] & 2 != 0);
        let (q, end) = query("db.shop.svc.cluster.local", 1, &[0, 0, 41, 4, 208, 0, 0, 0, 0, 0, 0]);
        let r = reply(&q, end, 1, many(), room(&q, end));
        assert!(r[7] == 60 && r[2] & 2 == 0);
    }

    #[test]
    fn web_requests_find_their_service() {
        let t = cluster();
        let to = |host: &str, path: &str| t.route(host, path).map(|w| (w.ip, w.ports, w.mixed));
        let web = |mixed| Some(("10.43.0.7".to_string(), vec![8080], mixed));
        let api = |mixed| Some(("10.43.0.8".to_string(), vec![80], mixed));
        assert_eq!(to("shop.k8s.firdock.local", "/"), web(true));
        assert_eq!(to("shop.k8s.firdock.local", "/apis"), web(true), "a prefix ends with a part of the path");
        assert_eq!(to("shop.k8s.firdock.local", "/api"), api(true));
        assert_eq!(to("shop.k8s.firdock.local", "/api/v2/x"), api(true));
        assert_eq!(to("shop.k8s.firdock.local", "/api/v2"), Some(("10.42.0.5".into(), vec![5432], true)));
        assert_eq!(to("a.shop.localhost", "/x"), web(false));
        assert_eq!(to("a.b.shop.localhost", "/x"), None);
        assert_eq!(to("x", "/"), None, "another controller's");
        assert_eq!(to("api.shop.k8s.firdock.local", "/"), api(false));
        assert_eq!(to("nobody.shop.k8s.firdock.local", "/"), None, "no load balancer has port 80");
        assert_eq!(to("k8s.firdock.local", "/"), None);
    }

    #[test]
    fn ports_come_to_the_mac() {
        let mut t = cluster();
        let on = |t: &Tables| t.on_mac().into_iter().map(|((proto, port), to)| format!("{proto} {port} {to}")).collect::<Vec<_>>();
        assert_eq!(on(&t), ["tcp 80 127.0.0.1:28080", "tcp 443 127.0.0.1:28443", "tcp 8080 10.43.0.7:8080", "tcp 30080 10.43.0.7:8080", "tcp 30081 10.43.0.8:80", "udp 30053 10.43.0.8:53"]);
        // Someone's own ingress controller.
        t.services.insert("ingress/nginx".into(), Service { ip: Some(Ipv4Addr::new(10, 43, 0, 9)), balancer: true, ports: vec![Port { name: "http".into(), proto: "tcp".into(), port: 80, node: 0 }], alias: None });
        assert_eq!(on(&t)[0], "tcp 80 10.43.0.9:80");
        assert_eq!(t.route("any.k8s.firdock.local", "/").unwrap().ip, "10.43.0.9");
        let waiting = objects(vec![object("a", json!({"spec": {"type": "LoadBalancer"}})), object("b", json!({"spec": {"type": "NodePort"}})), object("c", json!({"spec": {"type": "LoadBalancer"}, "status": {"loadBalancer": {"ingress": [{"hostname": "localhost"}]}}}))]);
        assert_eq!(unannounced("services", &waiting), ["namespaces/shop/services/a/status"]);
    }
}
