// The cluster's API, as its administrator.
use super::{API, DIR};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, IpAddr, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

const RETRY: Duration = Duration::from_secs(1);
const PATIENCE: Duration = Duration::from_secs(10);

/// All objects of a kind, by "namespace/name".
pub type Objects = BTreeMap<String, Value>;

#[derive(Clone)]
pub struct Api(TlsConnector);

/// The certificates k3s made: its own authority's, and the administrator's with its key.
pub fn credentials() -> Option<[String; 3]> {
    let file = |f: &str| std::fs::read_to_string(format!("{DIR}/k3s/server/tls/{f}")).ok();
    Some([file("server-ca.crt")?, file("client-admin.crt")?, file("client-admin.key")?])
}

impl Api {
    /// None until k3s has made the certificates.
    pub fn new() -> Option<Api> {
        let [ca, cert, key] = credentials()?;
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from_pem_slice(ca.as_bytes()).ok()?).ok()?;
        let chain = CertificateDer::pem_slice_iter(cert.as_bytes()).collect::<Result<_, _>>().ok()?;
        let config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, PrivateKeyDer::from_pem_slice(key.as_bytes()).ok()?)
            .ok()?;
        Some(Api(TlsConnector::from(Arc::new(config))))
    }

    // As with Docker, the end of an HTTP/1.0 answer is the end of the connection.
    async fn send(&self, method: &str, path: &str, kind: &str, body: &str) -> Option<(u16, BufReader<TlsStream<TcpStream>>)> {
        let tcp = TcpStream::connect(API).await.ok()?;
        let mut s = self.0.connect(ServerName::IpAddress(IpAddr::from(*API.ip())), tcp).await.ok()?;
        let head = format!("{method} {path} HTTP/1.0\r\nHost: {API}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n", body.len());
        s.write_all(&[head.as_bytes(), body.as_bytes()].concat()).await.ok()?;
        let mut r = BufReader::new(s);
        let (mut line, mut status) = (String::new(), None);
        while line != "\r\n" {
            line.clear();
            if r.read_line(&mut line).await.ok()? == 0 {
                return None;
            }
            status = status.or(line.split(' ').nth(1).and_then(|s| s.parse().ok()));
        }
        Some((status?, r))
    }

    async fn ask(&self, method: &str, path: &str, kind: &str, body: &str) -> Option<(u16, Vec<u8>)> {
        let whole = async {
            let (status, mut r) = self.send(method, path, kind, body).await?;
            let mut out = Vec::new();
            // It may close without saying goodbye.
            let _ = r.read_to_end(&mut out).await;
            Some((status, out))
        };
        tokio::time::timeout(PATIENCE, whole).await.ok()?
    }

    pub async fn get(&self, path: &str) -> Option<Value> {
        let (status, body) = self.ask("GET", path, "application/json", "").await?;
        serde_json::from_slice(&body).ok().filter(|_| status == 200)
    }

    pub async fn healthy(&self) -> bool {
        self.ask("GET", "/readyz", "application/json", "").await.is_some_and(|(status, _)| status == 200)
    }

    /// True also if it exists already.
    pub async fn create(&self, path: &str, object: &Value) -> bool {
        let r = self.ask("POST", path, "application/json", &object.to_string()).await;
        if let Some((status, body)) = r.as_ref().filter(|(s, _)| !matches!(s, 200..=299 | 409)) {
            eprintln!("agent: Kubernetes refused to create something in {path} ({status}): {}", String::from_utf8_lossy(body));
        }
        r.is_some_and(|(status, _)| matches!(status, 200..=299 | 409))
    }

    pub async fn change(&self, path: &str, change: &Value) {
        self.ask("PATCH", path, "application/merge-patch+json", &change.to_string()).await;
    }

    pub async fn delete(&self, path: &str) {
        self.ask("DELETE", path, "application/json", "").await;
    }

    /// Passes on all objects of a kind, and again each time one of them has changed. Ends only when it's dropped.
    pub async fn follow(&self, path: &str, on_change: impl Fn(&Objects)) {
        let path = format!("{path}?watch=1&allowWatchBookmarks=true&sendInitialEvents=true&resourceVersionMatch=NotOlderThan");
        loop {
            if let Some((200, mut lines)) = self.send("GET", &path, "application/json", "").await {
                let (mut all, mut complete, mut told, mut line) = (Objects::new(), false, true, String::new());
                while matches!(lines.read_line(&mut line).await, Ok(1..)) {
                    let Some(news) = apply(&mut all, &line, &mut complete) else { break };
                    told &= !news;
                    // What has arrived together is passed on together.
                    if !told && !lines.buffer().contains(&b'\n') {
                        on_change(&all);
                        told = true;
                    }
                    line.clear();
                }
            }
            tokio::time::sleep(RETRY).await;
        }
    }
}

/// Takes one event of a watch. Says whether there's something new to tell, or None if it can't go on from there.
/// What was there before comes first, up to a bookmark, and is told all at once.
fn apply(all: &mut Objects, line: &str, complete: &mut bool) -> Option<bool> {
    let mut e: Value = serde_json::from_str(line).ok()?;
    let mut object = e["object"].take();
    let meta = &mut object["metadata"];
    let name = |k: &str| meta[k].as_str().unwrap_or("").to_string();
    let key = format!("{}/{}", name("namespace"), name("name"));
    match e["type"].as_str() {
        Some("ADDED" | "MODIFIED") => {
            if let Some(m) = meta.as_object_mut() {
                m.remove("managedFields");
            }
            all.insert(key, object);
        }
        Some("DELETED") => drop(all.remove(&key)),
        Some("BOOKMARK") => {
            let end = meta["annotations"]["k8s.io/initial-events-end"] == "true";
            *complete |= end;
            return Some(end);
        }
        _ => return None,
    }
    Some(*complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watch_keeps_the_list_up_to_date() {
        let (mut all, mut complete) = (Objects::new(), false);
        let mut take = |line: &str| (apply(&mut all, line, &mut complete), all.keys().cloned().collect::<Vec<_>>());
        let a = r#"{"metadata":{"name":"a","namespace":"n","managedFields":[1]},"x":1}"#;
        assert_eq!(take(&format!(r#"{{"type":"ADDED","object":{a}}}"#)), (Some(false), vec!["n/a".into()]), "there may be more");
        assert_eq!(take(r#"{"type":"BOOKMARK","object":{"metadata":{"resourceVersion":"5"}}}"#).0, Some(false));
        assert_eq!(take(r#"{"type":"BOOKMARK","object":{"metadata":{"annotations":{"k8s.io/initial-events-end":"true"}}}}"#).0, Some(true));
        assert_eq!(take(r#"{"type":"ADDED","object":{"metadata":{"name":"node"}}}"#).0, Some(true));
        assert_eq!(take(&format!(r#"{{"type":"DELETED","object":{a}}}"#)), (Some(true), vec!["/node".into()]));
        assert_eq!(take(r#"{"type":"BOOKMARK","object":{"metadata":{"resourceVersion":"9"}}}"#).0, Some(false));
        assert!(take(r#"{"type":"ERROR","object":{"code":410}}"#).0.is_none() && take("half a li").0.is_none());
    }
}
