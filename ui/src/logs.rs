//! Container logs: a live stream from Docker, split into lines with their time and level.
//! The stream runs on its own thread and hands over lines in small batches.
use futures::channel::mpsc::UnboundedSender;
use gpui::SharedString;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Lines kept per container. Older ones drop off in chunks, so it rarely happens.
pub const KEEP: usize = 20_000;
pub const DROP: usize = 2_000;
/// Lines loaded when a container is opened.
const TAIL: usize = 2_000;
/// How long lines wait to be handed over together, so a burst draws once instead of per line.
const BATCH: Duration = Duration::from_millis(60);
const IDLE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Plain,
}

#[derive(Clone)]
pub struct Line {
    /// Nanoseconds since 1970, to put the lines of several containers in order. 0 when unknown.
    pub at: i128,
    /// Local wall-clock time, "13:33:50".
    pub time: SharedString,
    pub text: SharedString,
    pub lower: String,
    pub level: Level,
    pub stderr: bool,
}

impl Line {
    pub fn parse(raw: &str, stderr: bool) -> (Line, Option<i128>) {
        let (stamp, text) = match raw.split_once(' ') {
            Some((t, rest)) if t.len() >= 20 && t.as_bytes().get(4) == Some(&b'-') && t.ends_with('Z') => (Some(t), rest),
            _ => (None, raw),
        };
        let text = crate::data::strip_ansi(text.trim_end_matches('\r'));
        let lower = text.to_lowercase();
        let nanos = stamp.and_then(parse_rfc3339);
        let line = Line { at: nanos.unwrap_or(0), time: nanos.map(local_time).unwrap_or_default().into(), level: level(&lower), lower, text: text.into(), stderr };
        (line, nanos)
    }
}

/// The level a line declares, in the common shapes: `level=warn`, `"level":"error"`, `[ERROR]`,
/// `ERROR:`, `WARN `, `E1118` (glog) and plain words like "panic" or "fatal".
fn level(l: &str) -> Level {
    let head: String = l.chars().take(160).collect();
    let tagged = |w: &str| {
        [format!("level={w}"), format!("\"level\":\"{w}"), format!("lvl={w}"), format!("[{w}"), format!("{w}:"), format!(" {w} "), format!("|{w}|")]
            .iter()
            .any(|p| head.contains(p.as_str()))
            || head.starts_with(&format!("{w} "))
    };
    if ["error", "err", "fatal", "panic", "crit", "critical", "emerg", "alert"].iter().any(|w| tagged(w)) || head.contains("panic:") || head.contains("traceback (most recent") {
        Level::Error
    } else if ["warn", "warning"].iter().any(|w| tagged(w)) {
        Level::Warn
    } else if ["debug", "trace", "dbg"].iter().any(|w| tagged(w)) {
        Level::Debug
    } else if ["info", "notice"].iter().any(|w| tagged(w)) {
        Level::Info
    } else {
        Level::Plain
    }
}

/// "2026-11-18T13:33:50.123456789Z" → nanoseconds since 1970.
pub fn parse_rfc3339(s: &str) -> Option<i128> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let frac = s.get(19..).unwrap_or("").trim_start_matches('.').trim_end_matches('Z');
    let nanos: i64 = format!("{frac:0<9}").get(..9).and_then(|f| f.parse().ok()).unwrap_or(0);
    // Days from civil date (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86400 + h * 3600 + mi * 60 + se) as i128) * 1_000_000_000 + nanos as i128)
}

fn local_time(nanos: i128) -> String {
    let secs = (nanos / 1_000_000_000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return String::new();
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Streams a container's logs until `stop` is set: the last lines first, then each new one as it's
/// written. A stopped container's stream ends; it resumes where it left off once it runs again.
pub fn stream(socket: String, id: String, stop: Arc<AtomicBool>, tx: UnboundedSender<Vec<Line>>) {
    let mut last: Option<i128> = None;
    while !stop.load(Ordering::SeqCst) {
        if stream_once(&socket, &id, &stop, &tx, &mut last).is_err() {
            return; // The window stopped listening.
        }
        // Ended: the container stopped, or Docker isn't up. Asking Docker again would keep the VM awake,
        // so the daemon says when the container runs.
        loop {
            std::thread::sleep(IDLE);
            if stop.load(Ordering::SeqCst) || tx.is_closed() {
                return;
            }
            if crate::data::containers().iter().any(|c| c.id == id && c.running()) {
                break;
            }
        }
    }
}

/// Streams a container's logs until it stops, from after `last` on. `Err` means the receiver is gone.
pub fn stream_once(socket: &str, id: &str, stop: &AtomicBool, tx: &UnboundedSender<Vec<Line>>, last: &mut Option<i128>) -> Result<(), ()> {
    let since = match *last {
        Some(n) => format!("&since={}.{:09}", n / 1_000_000_000, n % 1_000_000_000),
        None => format!("&tail={TAIL}"),
    };
    let Ok(s) = UnixStream::connect(socket) else { return Ok(()) };
    read_stream(s, &format!("/containers/{id}/logs?stdout=1&stderr=1&follow=1&timestamps=1{since}"), stop, tx, last)
}

/// Reads one log stream to its end. `Err` means the receiver is gone.
fn read_stream(mut s: UnixStream, path: &str, stop: &AtomicBool, tx: &UnboundedSender<Vec<Line>>, last: &mut Option<i128>) -> Result<(), ()> {
    // HTTP/1.0, so Docker sends the raw stream rather than chunked encoding.
    if s.write_all(format!("GET {path} HTTP/1.0\r\nHost: docker\r\n\r\n").as_bytes()).is_err() {
        return Ok(());
    }
    let mut waiting = None;
    let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut chunk = [0u8; 32 * 1024];
    let mut body_at: Option<usize> = None;
    let mut framed: Option<bool> = None;
    let mut partial: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    let mut out: Vec<Line> = Vec::new();
    let mut flushed = Instant::now();
    // A resumed stream starts at the last instant already shown; only lines up to it are repeats.
    let resume_after = *last;
    // Complete lines are taken as each frame arrives, so stdout and stderr stay in written order.
    let take_lines = |p: &mut Vec<u8>, err: bool, out: &mut Vec<Line>, last: &mut Option<i128>| {
        while let Some(i) = p.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = p.drain(..=i).collect();
            let (line, nanos) = Line::parse(String::from_utf8_lossy(&raw[..raw.len() - 1]).as_ref(), err);
            if let (Some(n), Some(r)) = (nanos, resume_after) {
                if n <= r {
                    continue;
                }
            }
            if let Some(n) = nanos {
                *last = Some(last.map_or(n, |l| l.max(n)));
            }
            out.push(line);
        }
    };
    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        // Lines waiting to be shown go out within BATCH. With none, only `stop` needs a look now and then.
        let wait = if out.is_empty() { IDLE } else { BATCH };
        if waiting != Some(wait) {
            let _ = s.set_read_timeout(Some(wait));
            waiting = Some(wait);
        }
        let ended = match s.read(&mut chunk) {
            Ok(0) => true,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                false
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => false,
            Err(_) => true,
        };
        if body_at.is_none() {
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..p]).to_string();
                if !head.starts_with("HTTP/1.0 200") && !head.starts_with("HTTP/1.1 200") {
                    return Ok(());
                }
                buf.drain(..p + 4);
                body_at = Some(0);
            }
        }
        if body_at.is_some() {
            // A container without a TTY multiplexes stdout and stderr in 8-byte-headed frames.
            if framed.is_none() && buf.len() >= 8 {
                framed = Some(buf[0] <= 2 && buf[1..4] == [0, 0, 0]);
            }
            match framed {
                Some(true) => {
                    while buf.len() >= 8 {
                        let n = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
                        if buf.len() < 8 + n {
                            break;
                        }
                        let err = buf[0] == 2;
                        partial[err as usize].extend_from_slice(&buf[8..8 + n]);
                        buf.drain(..8 + n);
                        take_lines(&mut partial[err as usize], err, &mut out, last);
                    }
                }
                Some(false) => {
                    partial[0].append(&mut buf);
                    take_lines(&mut partial[0], false, &mut out, last);
                }
                None if ended => {
                    partial[0].append(&mut buf);
                    take_lines(&mut partial[0], false, &mut out, last);
                }
                None => {}
            }
        }
        if !out.is_empty() && (ended || flushed.elapsed() >= BATCH || out.len() >= 1000) {
            tx.unbounded_send(std::mem::take(&mut out)).map_err(|_| ())?;
            flushed = Instant::now();
        }
        if ended {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        for (l, want) in [
            ("time=\"x\" level=warning msg=\"[http] listening\"", Level::Warn),
            ("{\"level\":\"error\",\"msg\":\"boom\"}", Level::Error),
            ("2026/11/18 13:34:01 INFO api listening addr=:8080", Level::Info),
            ("[DEBUG] cache hit", Level::Debug),
            ("panic: runtime error: index out of range", Level::Error),
            ("LOG:  database system is ready to accept connections", Level::Plain),
            ("ERROR:  relation \"x\" does not exist", Level::Error),
        ] {
            assert_eq!(level(&l.to_lowercase()), want, "{l}");
        }
    }

    #[test]
    fn timestamps() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:01.5Z"), Some(1_500_000_000));
        assert_eq!(parse_rfc3339("2026-11-18T13:33:50.123456789Z"), Some(1_795_008_830_123_456_789));
        let (l, n) = Line::parse("2026-11-18T13:33:50.1Z hello \x1b[31mred\x1b[0m", false);
        assert_eq!(l.text.as_ref(), "hello red");
        assert!(n.is_some() && l.time.len() == 8);
    }

    /// Streams a real container: `FIRDOCK_TEST_CONTAINER=<name> cargo test -- --ignored live`.
    #[test]
    #[ignore]
    fn live() {
        let id = std::env::var("FIRDOCK_TEST_CONTAINER").unwrap();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let t = std::thread::spawn(move || stream(crate::data::docker_socket(), id, s2, tx));
        let start = Instant::now();
        let mut got = 0;
        while start.elapsed() < Duration::from_secs(4) {
            while let Ok(Some(b)) = rx.try_next() {
                for l in &b {
                    println!("{:?} {} {}", l.level, l.time, l.text);
                }
                got += b.len();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        stop.store(true, Ordering::SeqCst);
        t.join().unwrap();
        assert!(got > 0);
    }
}
