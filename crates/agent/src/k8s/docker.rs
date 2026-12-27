// Docker as Kubernetes sees it, on a socket of its own.
//
// The kubelet asks six times a second which containers there are, and every ten seconds for the statistics of
// each one and for all images. Docker takes several milliseconds per container and image for such an answer, a
// quarter of a core for two pods. But nothing changes without Docker saying so (state.rs). So answers are kept
// until it does, and statistics are read from where Docker would read them too.
use crate::{relay, state, DOCKER_SOCK};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::ready;
use std::io::Result;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

pub const SOCK: &str = "/run/firdock/k8s.sock";
const MAX_HEAD: usize = 64 * 1024;
const MAX_KEPT: usize = 256;
// All the kubelet's side reads of a container in a list. The rest is ten times as much to parse.
const FIELDS: [&str; 7] = ["Id", "Names", "Image", "ImageID", "Created", "Status", "Labels"];
// Containers of one group share one shim, as they do with containerd's own Kubernetes support.
const GROUP: &str = "io.containerd.runc.v2.group";

/// These move whenever a list of containers or images may have changed.
static CONTAINERS: AtomicU64 = AtomicU64::new(0);
static IMAGES: AtomicU64 = AtomicU64::new(0);

type Body = Arc<Vec<u8>>;
static KEPT: LazyLock<Mutex<HashMap<String, (u64, Body)>>> = LazyLock::new(Default::default);

/// Docker has reported something, or is about to answer a request that changes something.
pub fn changed(images: bool) {
    if images { &IMAGES } else { &CONTAINERS }.fetch_add(1, Ordering::SeqCst);
}

/// "GET /v1.44/images/json?all=1" without the version: its method, the parts of its path and what it asks for.
fn request(head: &[u8]) -> Option<(&str, Vec<&str>, &str)> {
    let line = std::str::from_utf8(head.split(|b| *b == b'\r').next()?).ok()?;
    let mut words = line.split(' ');
    let (method, target) = (words.next()?, words.next()?);
    let mut parts: Vec<&str> = target.split('?').next()?.split('/').skip(1).collect();
    if parts.first().is_some_and(|v| v.starts_with("v1.")) {
        parts.remove(0);
    }
    Some((method, parts, target))
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
}

/// What Docker says if all is well.
pub async fn ask(method: &str, target: &str) -> Option<Vec<u8>> {
    let mut s = UnixStream::connect(DOCKER_SOCK).await.ok()?;
    s.write_all(format!("{method} {target} HTTP/1.0\r\nHost: docker\r\n\r\n").as_bytes()).await.ok()?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.ok()?;
    let at = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let fine = buf.split(|b| *b == b' ').nth(1).is_some_and(|s| s.starts_with(b"2"));
    fine.then(|| buf.split_off(at + 4))
}

fn slim(list: Vec<u8>) -> Vec<u8> {
    let Ok(mut v) = serde_json::from_slice::<Value>(&list) else { return list };
    for c in v.as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
        c.retain(|k, _| FIELDS.contains(&k.as_str()));
    }
    v.to_string().into_bytes()
}

/// What the kubelet reads of a container's statistics: its processor time and the memory it can't do without.
fn statistics(id: &str) -> Option<Vec<u8>> {
    let group = state::cgroup(id)?;
    let file = |f: &str| std::fs::read_to_string(format!("/sys/fs/cgroup{group}/{f}")).ok();
    let field = |text: &str, key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')?.parse::<u64>().ok());
    let used = file("memory.current")?.trim().parse::<u64>().ok()?.saturating_sub(field(&file("memory.stat")?, "inactive_file")?);
    let time = field(&file("cpu.stat")?, "usage_usec")? * 1000;
    Some(json!({"cpu_stats": {"cpu_usage": {"total_usage": time}}, "memory_stats": {"usage": used}}).to_string().into_bytes())
}

// Docker only finds names that match something, so this says "doesn't begin with k8s_" the long way round.
const NOT_A_POD: &str = "^/?([^/k]|k([^8]|$)|k8([^s]|$)|k8s([^_]|$))";
const POD: &str = "io.kubernetes.pod.uid";

fn decoded(s: &str) -> String {
    let (mut out, b, mut i) = (Vec::new(), s.as_bytes(), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        out.push(hex.unwrap_or(if b[i] == b'+' { b' ' } else { b[i] }));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The same request for a list of containers, or to delete those that have ended, without those of pods: nobody
/// means them with `docker rm -f $(docker ps -aq)`. Who asks for them by name, ID or label still finds them.
pub fn without_pods(target: &str, what: &str) -> Option<String> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let (filters, mut rest): (Vec<&str>, Vec<&str>) = query.split('&').filter(|p| !p.is_empty()).partition(|p| p.starts_with("filters="));
    let filters = filters.first().map(|f| decoded(&f[8..])).filter(|f| !f.is_empty());
    let mut filters: Value = filters.map_or(Some(json!({})), |f| serde_json::from_str(&f).ok())?;
    let all = filters.as_object_mut()?;
    let (key, value) = match what {
        "prune" => ("label!", POD),
        _ if ["name", "id"].iter().any(|k| all.contains_key(*k)) || all.get("label").is_some_and(|l| l.to_string().contains("io.kubernetes.")) => return None,
        _ => ("name", NOT_A_POD),
    };
    match all.entry(key).or_insert(json!({})) {
        Value::Object(o) => drop(o.insert(value.into(), true.into())),
        Value::Array(a) => a.push(value.into()),
        _ => return None,
    }
    let filters = format!("filters={}", state::query(&filters.to_string()));
    rest.push(&filters);
    Some(format!("{path}?{}", rest.join("&")))
}

/// The image that a request wants to pull.
fn pulled(target: &str) -> Option<String> {
    let query = target.split_once('?')?.1;
    let param = |name: &str| query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('=')).map(decoded);
    Some(format!("{}:{}", param("fromImage")?, param("tag").filter(|t| !t.contains(':'))?))
}

/// Kubernetes pulls an image tagged `latest` each time, but no registry has one that was just built here.
async fn built_here(target: &str) -> bool {
    let Some(name) = pulled(target) else { return false };
    let image = ask("GET", &format!("/images/{name}/json")).await.and_then(|i| serde_json::from_slice::<Value>(&i).ok()).unwrap_or_default();
    let has = |origin: &str| image["Identity"][origin].as_array().is_some_and(|a| !a.is_empty());
    has("Build") && !has("Pull")
}

/// The answer to a request, if it needn't come from Docker.
async fn answer(method: &str, parts: &[&str], target: &str) -> Option<Body> {
    let moves = match (method, parts) {
        ("POST", ["images", "create"]) if built_here(target).await => return Some(Arc::new(br#"{"status":"Image is up to date"}"#.to_vec())),
        ("GET", ["containers", id, "stats"]) => return statistics(id).map(Arc::new),
        ("GET", ["containers", "json"]) => &CONTAINERS,
        ("GET", ["images", .., "json"]) => &IMAGES,
        _ => return None,
    };
    // Whatever happens while Docker answers makes that answer an old one.
    let now = moves.load(Ordering::SeqCst);
    if let Some((_, body)) = KEPT.lock().unwrap().get(target).filter(|(at, _)| *at == now) {
        return Some(body.clone());
    }
    let body = ask(method, target).await?;
    let body = Arc::new(if parts[0] == "containers" { slim(body) } else { body });
    let mut kept = KEPT.lock().unwrap();
    if kept.len() >= MAX_KEPT {
        kept.clear();
    }
    kept.insert(target.to_string(), (now, body.clone()));
    Some(body)
}

/// Has a pod's containers served by one shim, which saves 5 MB for each one after the first.
fn grouped(create: &[u8]) -> Option<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(create).ok()?;
    let pod = v["Labels"][POD].as_str()?.to_string();
    v["HostConfig"].as_object_mut()?.entry("Annotations").or_insert(json!({})).as_object_mut()?.insert(GROUP.into(), pod.into());
    Some(v.to_string().into_bytes())
}

async fn fill(c: &mut UnixStream, buf: &mut Vec<u8>, to: usize) -> Result<()> {
    let have = buf.len();
    if have < to {
        buf.resize(to, 0);
        c.read_exact(&mut buf[have..]).await?;
    }
    Ok(())
}

/// Hands a request on to Docker. It gets a connection that ends with its answer, so nothing has to be known about
/// how long that is.
async fn pass(mut c: UnixStream, mut buf: Vec<u8>, end: usize) -> Result<()> {
    let text = String::from_utf8_lossy(&buf[..end]).into_owned();
    let (method, parts, _) = request(text.as_bytes()).unwrap_or_default();
    let images = parts.first() == Some(&"images");
    let reads = matches!(method, "GET" | "HEAD");
    let mut head = text.trim_end().to_string();
    if header(&text, "upgrade").is_none() {
        head += "\r\nConnection: close";
    }
    let mut body = buf.split_off(end);
    if let (["containers", "create"], Some(length)) = (&parts[..], header(&text, "content-length").and_then(|n| n.parse().ok())) {
        fill(&mut c, &mut body, length).await?;
        if let Some(new) = grouped(&body) {
            head = head.lines().map(|l| if l.to_ascii_lowercase().starts_with("content-length:") { format!("Content-Length: {}\r\n", new.len()) } else { format!("{l}\r\n") }).collect::<String>().trim_end().into();
            body = new;
        }
    }
    let mut d = UnixStream::connect(DOCKER_SOCK).await?;
    d.write_all(&[head.as_bytes(), b"\r\n\r\n", &body].concat()).await?;
    let before = |_: &[u8]| {
        // Whoever is told that it's done must see it in the next list.
        if !reads {
            changed(images);
        }
        ready(Ok(()))
    };
    relay::relay(d, c, before, relay::as_is).await
}

async fn talk(mut c: UnixStream) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        let end = loop {
            if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            if buf.len() > MAX_HEAD || c.read_buf(&mut buf).await? == 0 {
                return Ok(());
            }
        };
        let kept = match request(&buf[..end]) {
            Some((method, parts, target)) => answer(method, &parts, target).await,
            None => None,
        };
        let Some(body) = kept else { return pass(c, buf, end).await };
        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len());
        c.write_all(&[head.as_bytes(), &body].concat()).await?;
        buf.drain(..end);
    }
}

pub async fn serve() -> Result<()> {
    let _ = std::fs::remove_file(SOCK);
    let l = UnixListener::bind(SOCK)?;
    loop {
        match l.accept().await {
            Ok((c, _)) => drop(tokio::spawn(talk(c))),
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_told_apart() {
        assert_eq!(request(b"GET /v1.44/containers/json?all=1 HTTP/1.1\r\nHost: d\r\n\r\n"), Some(("GET", vec!["containers", "json"], "/v1.44/containers/json?all=1")));
        assert_eq!(request(b"POST /images/a/b:c/tag HTTP/1.1\r\n").unwrap().1, ["images", "a", "b:c", "tag"]);
        assert_eq!(header("GET / HTTP/1.1\r\nContent-length: 12\r\n\r\n", "Content-Length"), Some("12"));
        assert!(request(b"nonsense").is_none());
        assert_eq!(pulled("/v1.44/images/create?fromImage=docker.io%2Flibrary%2Fapp&tag=latest").as_deref(), Some("docker.io/library/app:latest"));
        assert_eq!(pulled("/images/create?fromImage=app&tag=sha256%3Aab"), None, "that's exactly one image");
    }

    #[test]
    fn lists_keep_only_what_is_read() {
        let list = json!([{"Id": "a", "Names": ["/k8s_a"], "Status": "Up 5 minutes", "Labels": {"x": "y"}, "NetworkSettings": {"Networks": {}}, "Mounts": [], "Command": "sh"}]);
        let got: Value = serde_json::from_slice(&slim(list.to_string().into_bytes())).unwrap();
        assert_eq!(got, json!([{"Id": "a", "Names": ["/k8s_a"], "Status": "Up 5 minutes", "Labels": {"x": "y"}}]));
        assert_eq!(slim(b"odd".to_vec()), b"odd");
    }

    #[test]
    fn pods_are_left_out_unless_asked_for() {
        let filters = |target: &str| without_pods(target, "json").map(|t| {
            let (rest, f) = t.split_once("filters=").unwrap();
            (rest.to_string(), serde_json::from_str::<Value>(&decoded(f)).unwrap())
        });
        let name = json!({"name": {NOT_A_POD: true}});
        assert_eq!(filters("/v1.47/containers/json"), Some(("/v1.47/containers/json?".into(), name.clone())));
        assert_eq!(filters("/containers/json?all=1&filters=&size=1"), Some(("/containers/json?all=1&size=1&".into(), name)));
        let both = filters("/containers/json?filters=%7B%22status%22%3A%7B%22exited%22%3Atrue%7D%7D").unwrap().1;
        assert_eq!(both, json!({"status": {"exited": true}, "name": {NOT_A_POD: true}}));
        assert_eq!(filters("/containers/json?filters=%7B%22status%22%3A%5B%22exited%22%5D%7D").unwrap().1["status"], json!(["exited"]));
        for asked in [json!({"name": ["k8s_"]}), json!({"id": {"abc": true}}), json!({"label": ["io.kubernetes.pod.name=web"]})] {
            assert_eq!(filters(&format!("/containers/json?filters={}", state::query(&asked.to_string()))), None);
        }
        assert_eq!(filters("/containers/json?filters=odd"), None);
        let prune = without_pods("/v1.47/containers/prune?filters=%7B%22until%22%3A%7B%221h%22%3Atrue%7D%7D", "prune").unwrap();
        assert_eq!(decoded(&prune), "/v1.47/containers/prune?filters={\"label!\":{\"io.kubernetes.pod.uid\":true},\"until\":{\"1h\":true}}");
    }

    #[test]
    fn a_pods_containers_share_a_shim() {
        let create = |labels: Value| json!({"Image": "x", "Labels": labels, "HostConfig": {"Privileged": false, "Annotations": {"a": "b"}}}).to_string().into_bytes();
        let got: Value = serde_json::from_slice(&grouped(&create(json!({"io.kubernetes.pod.uid": "u1"}))).unwrap()).unwrap();
        assert_eq!(got["HostConfig"], json!({"Privileged": false, "Annotations": {"a": "b", GROUP: "u1"}}));
        assert!(grouped(&create(json!({}))).is_none() && grouped(b"odd").is_none());
    }

    #[tokio::test]
    async fn an_answer_is_kept_until_something_changes() {
        let now = CONTAINERS.load(Ordering::SeqCst);
        let body = Arc::new(b"[]".to_vec());
        KEPT.lock().unwrap().insert("/containers/json".into(), (now, body.clone()));
        assert_eq!(answer("GET", &["containers", "json"], "/containers/json").await, Some(body));
        changed(false);
        assert_eq!(answer("GET", &["containers", "json"], "/containers/json").await, None, "Docker isn't there to ask");
        assert_eq!(answer("POST", &["containers", "json"], "/containers/json").await, None);
    }
}
