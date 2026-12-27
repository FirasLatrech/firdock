//! Requests to Docker that carry something, or whose answer takes a while: pulls, new containers, tars.
//! Everything here blocks: call it off the UI thread. A `Cancel` ends it from anywhere by cutting the
//! connection, which is also how Docker learns that nobody wants the result any more.
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, MutexGuard};

/// Why a request came to nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum Fault {
    /// Nobody listens on the socket.
    Off,
    Canceled,
    /// Docker said no, in its own words.
    Refused { status: u16, message: String },
    /// The connection ended early, or a file on the Mac couldn't be read or written.
    Broken(String),
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Fault::Off => f.write_str("Firdock isn't running"),
            Fault::Canceled => f.write_str("Canceled"),
            Fault::Refused { message, .. } | Fault::Broken(message) => f.write_str(message),
        }
    }
}

impl From<Fault> for String {
    fn from(f: Fault) -> String {
        f.to_string()
    }
}

type Undo = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Cut {
    done: bool,
    next: u64,
    undo: HashMap<u64, Undo>,
}

/// Ends whatever was started with it. Clones end the same things.
#[derive(Clone, Default)]
pub struct Cancel(Arc<Mutex<Cut>>);

impl Cancel {
    fn lock(&self) -> MutexGuard<'_, Cut> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cancel(&self) {
        let undo = {
            let mut c = self.lock();
            c.done = true;
            std::mem::take(&mut c.undo)
        };
        undo.into_values().for_each(|u| u());
    }

    pub fn canceled(&self) -> bool {
        self.lock().done
    }

    /// `undo` runs when this is canceled, or now if it already was. Dropping the result forgets it.
    pub fn on_cancel(&self, undo: impl FnOnce() + Send + 'static) -> Armed {
        let mut c = self.lock();
        let id = c.next;
        c.next += 1;
        if c.done {
            drop(c);
            undo();
        } else {
            c.undo.insert(id, Box::new(undo));
        }
        Armed(self.clone(), id)
    }
}

pub struct Armed(Cancel, u64);

impl Drop for Armed {
    fn drop(&mut self) {
        self.0.lock().undo.remove(&self.1);
    }
}

/// What goes along with a request.
pub enum Body<'a> {
    Nothing,
    Json(&'a Value),
    /// A tar of any length, read as it's sent.
    Tar(&'a mut dyn Read),
}

/// Docker's answer. Read it for the body; a body that ends early is an error, never just shorter.
pub struct Reply {
    pub status: u16,
    /// Bytes to come, when Docker said.
    pub length: Option<u64>,
    r: BufReader<UnixStream>,
    chunked: bool,
    left: u64,
    ended: bool,
    cancel: Cancel,
    _armed: Armed,
}

impl Read for Reply {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.ended || out.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            if self.chunked {
                let mut size = String::new();
                self.r.read_line(&mut size)?;
                self.left = u64::from_str_radix(size.trim().split(';').next().unwrap_or(""), 16).map_err(|_| cut_short())?;
            }
            if self.left == 0 {
                self.ended = true;
                return Ok(0);
            }
        }
        let most = out.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.r.read(&mut out[..most])?;
        if n == 0 {
            // Without a length the end of the connection is the end of the body.
            self.ended = self.length.is_none() && !self.chunked;
            return if self.ended { Ok(0) } else { Err(cut_short()) };
        }
        if self.chunked || self.length.is_some() {
            self.left -= n as u64;
        }
        if self.chunked && self.left == 0 {
            self.r.read_line(&mut String::new())?;
        }
        Ok(n)
    }
}

fn cut_short() -> io::Error {
    io::Error::new(ErrorKind::UnexpectedEof, "Docker ended the connection early")
}

impl Reply {
    /// What went wrong while reading: what the reader said, unless it was cut on purpose.
    pub fn fault(&self, e: io::Error) -> Fault {
        if self.cancel.canceled() { Fault::Canceled } else { Fault::Broken(e.to_string()) }
    }

    /// Everything that's left of the body.
    pub fn rest(mut self) -> Result<Vec<u8>, Fault> {
        let mut body = Vec::new();
        match self.read_to_end(&mut body) {
            Ok(_) => Ok(body),
            Err(e) => Err(self.fault(e)),
        }
    }

    /// Hands over each line of JSON as Docker writes it. Docker reports a failure on the way as such a line.
    pub fn each_line(self, mut line: impl FnMut(&Value)) -> Result<(), Fault> {
        let status = self.status;
        let mut r = BufReader::new(self);
        let mut raw = Vec::new();
        loop {
            raw.clear();
            match r.read_until(b'\n', &mut raw) {
                Ok(0) => return Ok(()),
                Ok(_) => {}
                Err(e) => return Err(r.get_ref().fault(e)),
            }
            let Ok(v) = serde_json::from_slice::<Value>(&raw) else { continue };
            if let Some(e) = v["errorDetail"]["message"].as_str().or(v["error"].as_str()) {
                return Err(Fault::Refused { status, message: e.to_string() });
            }
            line(&v);
        }
    }
}

fn connect(cancel: &Cancel) -> Result<(UnixStream, Armed), Fault> {
    let s = UnixStream::connect(crate::data::docker_socket()).map_err(|_| Fault::Off)?;
    let other = s.try_clone().map_err(|e| Fault::Broken(e.to_string()))?;
    let armed = cancel.on_cancel(move || {
        let _ = other.shutdown(Shutdown::Both);
    });
    Ok((s, armed))
}

/// Sends a request and waits for the start of the answer. Docker's refusals are errors.
pub fn request(method: &str, path: &str, headers: &[(&str, &str)], send: Body, cancel: &Cancel) -> Result<Reply, Fault> {
    #[cfg(feature = "drive")]
    crate::drive::ASKED.lock().unwrap().push(format!("{method} {path}"));
    let (mut s, armed) = connect(cancel)?;
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: docker\r\nConnection: close\r\n");
    for (k, v) in headers {
        head += &format!("{k}: {v}\r\n");
    }
    let sent = match send {
        Body::Nothing => write!(s, "{head}Content-Length: 0\r\n\r\n"),
        Body::Json(v) => {
            let body = v.to_string();
            write!(s, "{head}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len())
        }
        Body::Tar(from) => {
            write!(s, "{head}Content-Type: application/x-tar\r\nTransfer-Encoding: chunked\r\n\r\n").map_err(|e| Fault::Broken(e.to_string()))?;
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let n = match from.read(&mut buf) {
                    Ok(n) => n,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    // Leaving now, without the closing chunk, tells Docker that this wasn't all of it.
                    Err(e) => return Err(if cancel.canceled() { Fault::Canceled } else { Fault::Broken(e.to_string()) }),
                };
                if n == 0 {
                    break s.write_all(b"0\r\n\r\n");
                }
                let chunk = write!(s, "{n:x}\r\n").and_then(|_| s.write_all(&buf[..n])).and_then(|_| s.write_all(b"\r\n"));
                if chunk.is_err() {
                    break chunk;
                }
            }
        }
    };
    let mut r = BufReader::new(s);
    // Docker may refuse before it has read everything. Then sending fails, and the answer says why.
    let answer = read_head(&mut r);
    let (status, chunked, length) = match (answer, sent) {
        _ if cancel.canceled() => return Err(Fault::Canceled),
        (Ok(a), _) => a,
        (Err(_), Err(e)) | (Err(e), Ok(())) => return Err(Fault::Broken(if e.kind() == ErrorKind::UnexpectedEof { cut_short().to_string() } else { e.to_string() })),
    };
    let left = if chunked { 0 } else { length.unwrap_or(u64::MAX) };
    let mut reply = Reply { status, length, r, chunked, left, ended: status == 204 || status == 304, cancel: cancel.clone(), _armed: armed };
    if status < 400 {
        return Ok(reply);
    }
    let mut body = Vec::new();
    let _ = reply.read_to_end(&mut body);
    let message = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["message"].as_str().map(String::from));
    let message = message.unwrap_or_else(|| String::from_utf8_lossy(&body).trim().to_string());
    Err(Fault::Refused { status, message: if message.is_empty() { format!("Docker returned an error ({status})") } else { message } })
}

fn read_head(r: &mut BufReader<UnixStream>) -> io::Result<(u16, bool, Option<u64>)> {
    loop {
        let mut line = String::new();
        r.read_line(&mut line)?;
        let status: u16 = line.split(' ').nth(1).and_then(|c| c.parse().ok()).ok_or_else(cut_short)?;
        let (mut chunked, mut length) = (false, None);
        loop {
            line.clear();
            r.read_line(&mut line)?;
            let header = line.trim().to_ascii_lowercase();
            match header.split_once(':') {
                Some(("transfer-encoding", v)) => chunked = v.contains("chunked"),
                Some(("content-length", v)) => length = v.trim().parse().ok(),
                Some(_) => {}
                None => break,
            }
        }
        if status != 100 {
            return Ok((status, chunked, length));
        }
    }
}

/// A short question or order, answered with JSON or nothing.
pub fn call(method: &str, path: &str, body: Option<&Value>) -> Result<Value, Fault> {
    let send = body.map_or(Body::Nothing, Body::Json);
    let body = request(method, path, &[], send, &Cancel::default())?.rest()?;
    Ok(serde_json::from_slice(&body).unwrap_or_default())
}

/// For anything the user typed or named, in a path or a query.
pub fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn reply(raw: &str) -> io::Result<Reply> {
        let (mut a, b) = UnixStream::pair().unwrap();
        a.write_all(raw.as_bytes()).unwrap();
        drop(a);
        let mut r = BufReader::new(b);
        let (status, chunked, length) = read_head(&mut r)?;
        let cancel = Cancel::default();
        let left = if chunked { 0 } else { length.unwrap_or(u64::MAX) };
        Ok(Reply { status, length, r, chunked, left, ended: false, _armed: cancel.on_cancel(|| {}), cancel })
    }

    #[test]
    fn bodies_of_every_shape() {
        let body = |raw: &str| reply(raw).unwrap().rest().map(|b| String::from_utf8(b).unwrap());
        assert_eq!(body("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x=y\r\nde\r\n0\r\n\r\n").unwrap(), "abcde");
        assert_eq!(body("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcdef").unwrap(), "abc");
        assert_eq!(body("HTTP/1.1 200 OK\r\n\r\nabc").unwrap(), "abc");
        assert_eq!(body("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\na").unwrap(), "a");
        // Half an answer must never look like all of it.
        assert!(body("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nab").is_err());
        assert!(body("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n").is_err());
        assert!(body("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc").is_err());
        assert!(reply("").is_err() && reply("nonsense").is_err());
    }

    #[test]
    fn a_failure_on_the_way_is_a_failure() {
        let mut seen = 0;
        let r = reply("HTTP/1.1 200 OK\r\n\r\n{\"status\":\"a\"}\r\n\r\n{\"status\":\"b\"}\n{\"errorDetail\":{\"message\":\"no space\"},\"error\":\"no space\"}\n{\"status\":\"c\"}\n").unwrap().each_line(|_| seen += 1);
        assert_eq!((seen, r), (2, Err(Fault::Refused { status: 200, message: "no space".into() })));
    }

    #[test]
    fn canceling_reaches_everything_still_open() {
        let (cancel, hits) = (Cancel::default(), Arc::new(AtomicU32::new(0)));
        let hit = |n: u32| {
            let hits = hits.clone();
            move || {
                hits.fetch_add(n, Ordering::SeqCst);
            }
        };
        let open = cancel.on_cancel(hit(1));
        drop(cancel.on_cancel(hit(100)));
        assert!(!cancel.canceled());
        cancel.clone().cancel();
        assert_eq!(hits.load(Ordering::SeqCst), 1, "what was finished is left alone");
        let _late = cancel.on_cancel(hit(10));
        assert_eq!(hits.load(Ordering::SeqCst), 11, "what starts later ends at once");
        drop(open);
        assert!(cancel.canceled());
    }

    #[test]
    fn encodes_what_a_url_would_misread() {
        assert_eq!(enc("ghcr.io/a b:1@x&y"), "ghcr.io%2Fa%20b%3A1%40x%26y");
    }
}
