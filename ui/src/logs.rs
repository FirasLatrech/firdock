//! Container logs: a live stream from Docker, read on a thread of its own and handed over in small batches.
//! What comes out is what `docker logs` prints, line for line.
use crate::lines::{self, About, Ansi, Level, Lines, Span};
use futures::channel::mpsc::UnboundedSender;
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long lines wait to be handed over together, so a burst draws once instead of for each line.
const BATCH: Duration = Duration::from_millis(80);
/// Nothing for this long after the first lines, and those written so far have all come.
const QUIET: Duration = Duration::from_millis(15);
/// A container that never stops writing is never quiet.
const PATIENCE: Duration = Duration::from_millis(400);
/// "2026-11-18T13:33:50.123456789Z ", which Docker puts in front of what it sends.
const STAMP: usize = 31;
/// Docker sends longer lines in pieces of this size.
const PIECE: usize = 16 * 1024;

pub enum News {
    Lines(Lines),
    /// Everything written before now has been handed over.
    CaughtUp,
    /// The container stopped, or Docker is gone.
    Ended(Last),
    /// Docker said no, and why.
    Refused(String),
}

/// Where a stream was when it ended: the time of the last line, and how many lines have it.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Last {
    nanos: i64,
    lines: usize,
}

pub enum From {
    /// The last so many lines.
    Tail(usize),
    Last(Last),
}

#[derive(Default)]
struct Line {
    over: bool,
    socket: Option<UnixStream>,
}

/// An open stream. It ends when this is dropped.
pub struct Stream(Arc<Mutex<Line>>);

impl Drop for Stream {
    fn drop(&mut self) {
        let mut line = self.0.lock().unwrap_or_else(|e| e.into_inner());
        line.over = true;
        if let Some(s) = line.socket.take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

/// Streams a container's log: what's asked for first, then each line as it's written. `source` comes back with
/// everything, to tell several streams on one channel apart.
pub fn open(socket: String, id: &str, source: u8, from: From, tx: UnboundedSender<(u8, News)>) -> Stream {
    let (after, last) = match from {
        From::Tail(n) => (format!("&tail={n}"), Last::default()),
        From::Last(l) => (format!("&since={}.{:09}", l.nanos / 1_000_000_000, l.nanos % 1_000_000_000), l),
    };
    let path = format!("/containers/{id}/logs?stdout=1&stderr=1&follow=1&timestamps=1{after}");
    let line = Arc::new(Mutex::new(Line::default()));
    let stream = Stream(line.clone());
    std::thread::spawn(move || {
        let mut reader = Reader { source, skip: last, last, ..Default::default() };
        let mut send = |n| tx.unbounded_send((source, n)).is_ok();
        if let Ok(s) = UnixStream::connect(&socket) {
            {
                let mut line = line.lock().unwrap_or_else(|e| e.into_inner());
                if line.over {
                    return;
                }
                line.socket = s.try_clone().ok();
            }
            if let Err(why) = read(s, &path, &mut reader, &mut send) {
                send(News::Refused(why));
                return;
            }
        }
        send(News::Ended(reader.last));
    });
    stream
}

fn read(mut s: UnixStream, path: &str, reader: &mut Reader, send: &mut dyn FnMut(News) -> bool) -> Result<(), String> {
    // HTTP/1.0, so Docker sends the raw stream rather than chunked encoding.
    if s.write_all(format!("GET {path} HTTP/1.0\r\nHost: docker\r\n\r\n").as_bytes()).is_err() {
        return Ok(());
    }
    let (mut buf, mut chunk, mut waiting) = (Vec::with_capacity(64 * 1024), vec![0u8; 64 * 1024], None);
    let (mut body, mut framed, mut caught_up) = (false, None, false);
    let (opened, mut first) = (Instant::now(), Instant::now());
    loop {
        let pending = reader.out.len() > 0;
        // With nothing to hand over it waits for as long as it takes, which costs nothing.
        let wait = if !caught_up && body { Some(QUIET) } else if pending { Some(BATCH) } else { None };
        if waiting != Some(wait) {
            let _ = s.set_read_timeout(wait);
            waiting = Some(wait);
        }
        let (mut quiet, mut ended) = (false, false);
        match s.read(&mut chunk) {
            Ok(0) => ended = true,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => quiet = true,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => ended = true,
        }
        if !body {
            let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                if ended {
                    return Ok(());
                }
                continue;
            };
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            buf.drain(..end + 4);
            if head.split(' ').nth(1) != Some("200") {
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = s.read_to_end(&mut buf);
                let said = serde_json::from_slice::<serde_json::Value>(&buf).ok().and_then(|v| v["message"].as_str().map(String::from));
                return Err(said.unwrap_or_else(|| "Docker didn't hand over the log".into()));
            }
            body = true;
        }
        // Without a terminal, stdout and stderr come in frames with a head of 8 bytes. With one it's plain text.
        if framed.is_none() && (buf.len() >= 8 || ended && !buf.is_empty()) {
            framed = Some(buf[0] <= 2 && buf.get(1..4) == Some(&[0, 0, 0]));
        }
        let mut at = 0;
        match framed {
            Some(true) => {
                while let Some(h) = buf.get(at..at + 8) {
                    let n = u32::from_be_bytes([h[4], h[5], h[6], h[7]]) as usize;
                    let Some(piece) = buf.get(at + 8..at + 8 + n) else { break };
                    reader.piece(piece, h[0] == 2);
                    at += 8 + n;
                }
            }
            Some(false) => {
                while let Some(n) = buf[at..].iter().position(|b| *b == b'\n') {
                    reader.whole(&buf[at..at + n]);
                    at += n + 1;
                }
                if ended && at < buf.len() {
                    reader.whole(&buf[at..]);
                    at = buf.len();
                }
            }
            None => {}
        }
        buf.drain(..at);
        if ended {
            // The last line may have no newline.
            reader.finish();
        }
        if !pending {
            first = Instant::now();
        }
        if reader.out.len() > 0 && (ended || quiet || first.elapsed() >= BATCH || reader.out.len() >= 5000) && !send(News::Lines(std::mem::take(&mut reader.out))) {
            return Ok(());
        }
        if !caught_up && (ended || quiet || opened.elapsed() > PATIENCE) {
            caught_up = true;
            send(News::CaughtUp);
        }
        if ended {
            return Ok(());
        }
    }
}

/// Turns what Docker sends into lines.
#[derive(Default)]
struct Reader {
    source: u8,
    /// The beginning of a line that isn't complete, for stdout and stderr.
    half: [Vec<u8>; 2],
    ansi: [Ansi; 2],
    before: [Level; 2],
    /// Lines up to here were handed over by an earlier stream.
    skip: Last,
    last: Last,
    out: Lines,
    text: String,
    spans: Vec<Span>,
}

impl Reader {
    /// One frame. Docker puts the time in front of each, also when it only goes on with a long line.
    fn piece(&mut self, mut piece: &[u8], err: bool) {
        loop {
            let half = &mut self.half[err as usize];
            if !half.is_empty() && stamp(piece).is_some() {
                piece = &piece[STAMP..];
            }
            let end = piece.iter().position(|b| *b == b'\n');
            half.extend_from_slice(&piece[..end.unwrap_or(piece.len())]);
            let Some(end) = end else { return };
            let whole = std::mem::take(half);
            self.line(&whole, err);
            piece = &piece[end + 1..];
            if piece.is_empty() {
                return;
            }
        }
    }

    /// A whole line of a container with a terminal, where long lines have times inside.
    fn whole(&mut self, line: &[u8]) {
        if line.len() <= STAMP + PIECE {
            return self.line(line, false);
        }
        let (mut out, mut rest) = (line[..STAMP + PIECE].to_vec(), &line[STAMP + PIECE..]);
        while !rest.is_empty() {
            let skip = if stamp(rest).is_some() { STAMP } else { 0 };
            let end = (skip + PIECE).min(rest.len());
            out.extend_from_slice(&rest[skip..end]);
            rest = &rest[end..];
        }
        self.line(&out, false);
    }

    fn finish(&mut self) {
        for err in [false, true] {
            let half = std::mem::take(&mut self.half[err as usize]);
            if !half.is_empty() {
                self.line(&half, err);
            }
        }
    }

    fn line(&mut self, raw: &[u8], err: bool) {
        let nanos = stamp(raw);
        let raw = if nanos.is_some() { &raw[STAMP..] } else { raw };
        let nanos = nanos.unwrap_or(self.last.nanos);
        if nanos < self.skip.nanos {
            return;
        }
        if nanos == self.skip.nanos && self.skip.lines > 0 {
            self.skip.lines -= 1;
            return;
        }
        match nanos.cmp(&self.last.nanos) {
            std::cmp::Ordering::Greater => self.last = Last { nanos, lines: 1 },
            std::cmp::Ordering::Equal => self.last.lines += 1,
            // stdout and stderr can overtake each other a little.
            std::cmp::Ordering::Less => {}
        }
        self.text.clear();
        self.spans.clear();
        let raw = String::from_utf8_lossy(raw);
        self.ansi[err as usize].read(raw.trim_end_matches('\r'), &mut self.text, &mut self.spans);
        let own = lines::level(&self.text);
        // A stack trace belongs to the error above it.
        let goes_on = self.text.starts_with([' ', '\t']) || self.text.starts_with("Caused by:");
        let before = &mut self.before[err as usize];
        let level = own.unwrap_or(if goes_on && matches!(before, Level::Error | Level::Warn) { *before } else { Level::Plain });
        *before = level;
        self.out.push(&self.text, &self.spans, About { nanos, source: self.source, stderr: err, level, says: own.is_some() });
    }
}

/// The time in front of a line, in nanoseconds since 1970.
fn stamp(b: &[u8]) -> Option<i64> {
    (b.len() >= STAMP && b[STAMP - 1] == b' ' && b[STAMP - 2] == b'Z').then(|| time(&b[..STAMP - 1])).flatten()
}

fn time(b: &[u8]) -> Option<i64> {
    let n = |from: usize, to: usize| b.get(from..to)?.iter().try_fold(0i64, |a, c| c.is_ascii_digit().then(|| a * 10 + (c - b'0') as i64));
    if b.get(4) != Some(&b'-') || b.get(10) != Some(&b'T') {
        return None;
    }
    let (y, mo, d, h, mi, s) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    let digits = b[19..].iter().skip(1).take(9).take_while(|c| c.is_ascii_digit()).count();
    let part = if b.get(19) == Some(&b'.') { n(20, 20 + digits)? * 10i64.pow(9 - digits as u32) } else { 0 };
    // Days from civil date (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    // Docker writes the year 1 for "never", which nanoseconds don't reach.
    (days * 86400 + h * 3600 + mi * 60 + s).checked_mul(1_000_000_000)?.checked_add(part)
}

/// "2026-11-18T13:33:50.123456789Z" → nanoseconds since 1970.
pub fn parse_rfc3339(s: &str) -> Option<i128> {
    time(s.as_bytes()).map(i128::from)
}

/// Local wall-clock time, "13:33:50".
pub fn local_time(nanos: i128) -> String {
    let secs = (nanos / 1_000_000_000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if nanos == 0 || unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return String::new();
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Writes a container's whole log to a file, just as `docker logs` prints it.
pub fn save(socket: &str, id: &str, file: &std::path::Path) -> Result<u64, String> {
    let gone = |_| "Docker isn't answering".to_string();
    let mut s = std::io::BufReader::with_capacity(256 * 1024, UnixStream::connect(socket).map_err(gone)?);
    s.get_mut().write_all(format!("GET /containers/{id}/logs?stdout=1&stderr=1 HTTP/1.0\r\nHost: docker\r\n\r\n").as_bytes()).map_err(gone)?;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut b = [0];
        s.read_exact(&mut b).map_err(gone)?;
        head.push(b[0]);
    }
    let head = String::from_utf8_lossy(&head).to_lowercase();
    if head.split(' ').nth(1) != Some("200") {
        return Err("Docker didn't hand over the log".into());
    }
    let cannot = |e: std::io::Error| format!("The file can't be written: {e}");
    let mut out = std::io::BufWriter::new(std::fs::File::create(file).map_err(cannot)?);
    let mut written = 0;
    if !head.contains("multiplexed-stream") {
        written = std::io::copy(&mut s, &mut out).map_err(cannot)?;
    } else {
        let mut h = [0u8; 8];
        while s.read_exact(&mut h).is_ok() {
            let n = u32::from_be_bytes([h[4], h[5], h[6], h[7]]) as u64;
            written += std::io::copy(&mut (&mut s).take(n), &mut out).map_err(cannot)?;
        }
    }
    out.flush().map_err(cannot)?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "2026-11-18T13:33:50.123456789Z ";

    fn texts(r: &Reader) -> Vec<String> {
        (0..r.out.len()).map(|i| r.out.line(i).text.to_string()).collect()
    }

    #[test]
    fn times() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:01.5Z"), Some(1_500_000_000));
        assert_eq!(parse_rfc3339("2026-11-18T13:33:50.123456789Z"), Some(1_795_008_830_123_456_789));
        assert_eq!(parse_rfc3339("2026-11-18T13:33:50Z"), Some(1_795_008_830_000_000_000));
        assert_eq!(stamp(T.as_bytes()), Some(1_795_008_830_123_456_789));
        assert_eq!(parse_rfc3339("0001-01-01T00:00:00Z"), None, "Docker's word for never");
        assert_eq!((parse_rfc3339("yesterday"), stamp(b"2026"), local_time(0).as_str()), (None, None, ""));
        assert_eq!(local_time(1_795_008_830_123_456_789).len(), 8);
    }

    #[test]
    fn a_long_line_is_one_line_without_times_inside() {
        let mut r = Reader::default();
        let (a, b) = ("x".repeat(PIECE), "y".repeat(PIECE));
        for piece in [format!("{T}{a}"), format!("{T}{b}"), format!("{T}end\n")] {
            r.piece(piece.as_bytes(), false);
        }
        r.piece(format!("{T}next\n").as_bytes(), false);
        assert_eq!(texts(&r), [format!("{a}{b}end"), "next".into()]);
        // With a terminal there are no frames to tell the pieces by.
        let mut r = Reader::default();
        r.whole(format!("{T}{a}{T}{b}{T}end\r").as_bytes());
        assert_eq!(texts(&r), [format!("{a}{b}end")]);
    }

    #[test]
    fn both_outputs_can_be_in_the_middle_of_a_line() {
        let mut r = Reader::default();
        r.piece(format!("{T}out").as_bytes(), false);
        r.piece(format!("{T}err\n").as_bytes(), true);
        r.piece(format!("{T}put\n").as_bytes(), false);
        r.piece(format!("{T}no newline").as_bytes(), false);
        assert_eq!(texts(&r), ["err", "output"]);
        r.finish();
        assert_eq!(texts(&r), ["err", "output", "no newline"]);
        assert!(r.out.line(0).about.stderr && !r.out.line(1).about.stderr);
    }

    #[test]
    fn going_on_repeats_nothing_and_leaves_nothing_out() {
        let mut r = Reader::default();
        r.piece(format!("{T}a\n{T}b\n").as_bytes(), false);
        let last = r.last;
        assert_eq!(last, Last { nanos: 1_795_008_830_123_456_789, lines: 2 });
        // Three lines in the same nanosecond, of which two had been shown.
        let mut r = Reader { skip: last, last, ..Default::default() };
        r.piece(format!("{T}a\n{T}b\n{T}c\n2026-11-18T13:33:51.000000000Z d\n").as_bytes(), false);
        assert_eq!(texts(&r), ["c", "d"]);
        assert_eq!(r.last.lines, 1);
    }

    #[test]
    fn a_stack_trace_belongs_to_its_error() {
        let mut r = Reader::default();
        for l in ["ERROR it broke", "\tat a.b(C.java:1)", "Caused by: that", "fine again", "  indented"] {
            r.piece(format!("{T}{l}\n").as_bytes(), true);
        }
        let got: Vec<_> = (0..5).map(|i| (r.out.line(i).about.level, r.out.line(i).about.says)).collect();
        assert_eq!(got, [(Level::Error, true), (Level::Error, false), (Level::Error, false), (Level::Plain, false), (Level::Plain, false)]);
    }

    /// Streams a real container: `FIRDOCK_TEST_CONTAINER=<name> cargo test -- --ignored live`.
    #[test]
    #[ignore]
    fn live() {
        let id = std::env::var("FIRDOCK_TEST_CONTAINER").unwrap();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let stream = open(crate::data::docker_socket(), &id, 0, From::Tail(2000), tx);
        let (start, mut got) = (Instant::now(), 0);
        while start.elapsed() < Duration::from_secs(4) {
            while let Ok((_, News::Lines(l))) = rx.try_recv() {
                for i in 0..l.len() {
                    println!("{:?} {} {}", l.line(i).about.level, local_time(l.line(i).about.nanos.into()), l.line(i).text);
                }
                got += l.len();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(stream);
        assert!(got > 0);
    }
}
