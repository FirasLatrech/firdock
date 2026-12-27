// What Docker's clients hear while Docker can't start: why it can't, instead of nothing for a minute.
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{watch, Notify};

const LONGEST_WAIT: Duration = Duration::from_secs(30);
const MAX_HEAD: usize = 64 * 1024;

/// Where the Mac keeps what is `/mnt/firdock` here.
pub static CONFIG: OnceLock<String> = OnceLock::new();

#[derive(Clone, Default)]
struct Tries {
    failed: u64,
    /// By program. containerd comes first, and without it dockerd can't start either.
    why: BTreeMap<&'static str, String>,
}

static TRIES: LazyLock<watch::Sender<Tries>> = LazyLock::new(Default::default);
static AGAIN: Notify = Notify::const_new();

/// One of Docker's programs ended before it was of any use, with these last words.
pub fn failed(name: &'static str, words: &str) {
    TRIES.send_modify(|t| {
        t.failed += 1;
        t.why.insert(name, explain(name, words));
    });
    crate::state::changed();
}

/// Docker answers.
pub fn works() {
    if TRIES.send_if_modified(|t| !std::mem::take(&mut t.why).is_empty()) {
        crate::state::changed();
    }
}

pub fn why() -> Option<String> {
    TRIES.borrow().why.values().next().cloned()
}

fn explain(name: &str, words: &str) -> String {
    let words = words.trim();
    // "unable to configure the Docker daemon with file ...: what's wrong". Docker is given a copy of someone's settings.
    let mistake = ["/mnt/firdock/daemon.json: ", "/run/firdock/daemon.json: "].iter().find_map(|f| Some(words.split_once(f)?.1));
    if let Some(mistake) = mistake {
        let folder = CONFIG.get().map_or("/mnt/firdock", String::as_str);
        return format!("Docker can't start because of a mistake in {folder}/daemon.json: {mistake}. Correct it, or delete the file to use the usual settings, and try again.");
    }
    format!("Docker can't start: {name} says: {}", if words.is_empty() { "nothing. See `firdock logs`" } else { words })
}

/// Waits before the next try, longer each time, but not if a client is waiting.
pub async fn pause(last: Duration) -> Duration {
    let wait = (last * 2).clamp(Duration::from_secs(1), LONGEST_WAIT);
    let _ = tokio::time::timeout(wait, AGAIN.notified()).await;
    wait
}

/// For a client that wants Docker now: whether it has failed since then.
pub struct Client(u64);

impl Client {
    /// Someone may just have corrected what was wrong, so `try_again` doesn't wait for the next try.
    pub fn new(try_again: bool) -> Client {
        let t = TRIES.borrow();
        if try_again && !t.why.is_empty() {
            AGAIN.notify_one();
        }
        Client(t.failed)
    }

    pub fn failed(&self) -> Option<String> {
        (TRIES.borrow().failed > self.0).then(why).flatten()
    }
}

/// Passes on what a program says, and returns the last of it.
pub async fn last_words(out: impl AsyncRead + Unpin) -> String {
    let mut lines = BufReader::new(out).split(b'\n');
    let mut last = String::new();
    while let Ok(Some(line)) = lines.next_segment().await {
        let line = String::from_utf8_lossy(&line).into_owned();
        eprintln!("{line}");
        if !line.trim().is_empty() {
            last = line;
        }
    }
    last
}

/// Answers a request in Docker's place.
pub async fn answer(mut client: impl AsyncRead + AsyncWrite + Unpin, why: &str) {
    let mut head = Vec::new();
    while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < MAX_HEAD {
        match client.read_buf(&mut head).await {
            Ok(1..) => {}
            _ => return,
        }
    }
    let body = json!({"message": why}).to_string();
    // The answer to HEAD has no body, only its length.
    let shown = if head.starts_with(b"HEAD ") { "" } else { &body };
    let all = format!("HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{shown}", body.len());
    let _ = client.write_all(all.as_bytes()).await;
    let _ = client.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn clients_hear_why() {
        let _ = CONFIG.set("/Users/me/.firdock/config".into());
        let first = Client::new(true);
        assert_eq!(first.failed(), None);
        failed("dockerd", "unable to configure the Docker daemon with file /mnt/firdock/daemon.json: invalid character '}'\n");
        let why = first.failed().unwrap();
        assert!(why.starts_with("Docker can't start because of a mistake in /Users/me/.firdock/config/daemon.json: invalid character '}'. Correct it"), "{why}");
        // One that comes later waits for the next try, and has it made at once.
        let second = Client::new(true);
        assert_eq!(second.failed(), None);
        tokio::time::timeout(Duration::from_millis(500), pause(LONGEST_WAIT)).await.unwrap();
        failed("containerd", "disk full");
        assert_eq!(second.failed().unwrap(), "Docker can't start: containerd says: disk full");
        works();
        assert!(super::why().is_none() && first.failed().is_none());
    }

    #[tokio::test]
    async fn an_answer_is_what_docker_would_send() {
        for (ask, body) in [("GET /info", true), ("HEAD /_ping", false)] {
            let (mut c, s) = tokio::io::duplex(1024);
            tokio::spawn(async move { answer(s, "no \"disk\"").await });
            c.write_all(format!("{ask} HTTP/1.1\r\nHost: d\r\n\r\n").as_bytes()).await.unwrap();
            let mut got = String::new();
            c.read_to_string(&mut got).await.unwrap();
            assert!(got.starts_with("HTTP/1.1 500 ") && got.contains("Content-Length: 25\r\n"), "{got}");
            assert_eq!(got.ends_with("{\"message\":\"no \\\"disk\\\"\"}"), body);
        }
        assert_eq!(last_words(&b"time=1 level=warn\nfailed to start daemon: x\n\n"[..]).await, "failed to start daemon: x");
    }
}
