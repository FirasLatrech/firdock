//! Just enough of gRPC to ask BuildKit, which Docker serves on its own socket: HTTP/2 with one call on each
//! connection, so there is nothing to keep apart, and a reader for the messages.
use std::io::{BufReader, Error, ErrorKind, Read, Result, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

// Docker only passes the connection on. `listen` tells our daemon that this isn't a build, so it doesn't
// keep the VM awake (`follows_builds` in crates/firdock/src/daemon.rs).
const HELLO: &[u8] = b"POST /grpc?listen HTTP/1.1\r\nHost: docker\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n";
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RESET: u8 = 3;
const SETTINGS: u8 = 4;
const PING: u8 = 6;
const GO_AWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;
const CONTINUATION: u8 = 9;

const END_STREAM: u8 = 1;
const ACK: u8 = 1;
const END_HEADERS: u8 = 4;
const PADDED: u8 = 8;
const PRIORITY: u8 = 32;

const STREAM: u32 = 1;
const MAX_FRAME: usize = 1 << 20;
const MAX_MESSAGE: usize = 64 << 20;
// As much as HTTP/2 allows on its way at once. Reading never stops here, so nothing has to be held back.
const WINDOW: u32 = (1 << 31) - 1;
const FIRST_WINDOW: u32 = 65535;

/// Ends its call from another thread, or when it's dropped.
#[derive(Default)]
pub struct Cord(Arc<Mutex<Pulled>>);

/// The end of the cord that goes along with the call.
pub struct Tied(Arc<Mutex<Pulled>>);

#[derive(Default)]
struct Pulled(bool, Option<UnixStream>);

impl Cord {
    pub fn tie(&self) -> Tied {
        Tied(self.0.clone())
    }
}

impl Drop for Cord {
    fn drop(&mut self) {
        let mut p = self.0.lock().unwrap();
        p.0 = true;
        if let Some(s) = p.1.take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

impl Tied {
    fn hold(&self, s: &UnixStream) -> Result<()> {
        let mut p = self.0.lock().unwrap();
        if p.0 {
            return Err(ErrorKind::ConnectionAborted.into());
        }
        p.1 = Some(s.try_clone()?);
        Ok(())
    }
}

fn frame(kind: u8, flags: u8, stream: u32, body: &[u8]) -> Vec<u8> {
    let mut f = (body.len() as u32).to_be_bytes()[1..].to_vec();
    f.extend([kind, flags]);
    f.extend(stream.to_be_bytes());
    f.extend(body);
    f
}

// A header as it is, without the tables and codes that make them shorter. All of ours are short already.
fn header(name: &str, value: &str) -> Vec<u8> {
    [&[0, name.len() as u8], name.as_bytes(), &[value.len() as u8], value.as_bytes()].concat()
}

/// Makes a call and hands over each message of the answer, until `each` returns false or the answer ends.
pub fn call(socket: &str, method: &str, request: &[u8], cord: &Tied, mut each: impl FnMut(&[u8]) -> bool) -> Result<()> {
    let mut s = UnixStream::connect(socket)?;
    cord.hold(&s)?;
    s.write_all(HELLO)?;
    let mut r = BufReader::new(s.try_clone()?);
    let mut answer = Vec::new();
    while !answer.ends_with(b"\r\n\r\n") {
        let mut b = [0];
        r.read_exact(&mut b)?;
        answer.push(b[0]);
    }
    if !answer.starts_with(b"HTTP/1.1 101") {
        return Err(ErrorKind::Unsupported.into());
    }
    let settings = [(1u16, 0u32), (2, 0), (4, WINDOW)].map(|(k, v)| [&k.to_be_bytes()[..], &v.to_be_bytes()].concat()).concat();
    let headers = [(":method", "POST"), (":scheme", "http"), (":path", method), (":authority", "docker"), ("content-type", "application/grpc"), ("te", "trailers")].map(|(n, v)| header(n, v)).concat();
    let message = [&[0], &(request.len() as u32).to_be_bytes()[..], request].concat();
    let hello = [
        PREFACE.to_vec(),
        frame(SETTINGS, 0, 0, &settings),
        frame(WINDOW_UPDATE, 0, 0, &(WINDOW - FIRST_WINDOW).to_be_bytes()),
        frame(HEADERS, END_HEADERS, STREAM, &headers),
        frame(DATA, END_STREAM, STREAM, &message),
    ];
    s.write_all(&hello.concat())?;
    converse(&mut r, &mut s, &mut each)
}

fn converse(r: &mut impl Read, w: &mut impl Write, each: &mut impl FnMut(&[u8]) -> bool) -> Result<()> {
    let (mut data, mut block, mut taken, mut last) = (Vec::new(), Vec::new(), 0u32, false);
    // If nobody takes this any more, the whole answer may still be here. Reading finds out if it isn't.
    let mut say = |f: Vec<u8>| drop(w.write_all(&f));
    loop {
        let mut head = [0; 9];
        r.read_exact(&mut head)?;
        let (len, kind, flags) = (u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize, head[3], head[4]);
        if len > MAX_FRAME {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut body = vec![0; len];
        r.read_exact(&mut body)?;
        match kind {
            DATA => {
                data.extend_from_slice(inside(&body, flags & PADDED)?);
                while let Some(n) = data.get(1..5).map(|n| u32::from_be_bytes(n.try_into().unwrap()) as usize) {
                    if n > MAX_MESSAGE {
                        return Err(ErrorKind::InvalidData.into());
                    }
                    let Some(message) = data.get(5..5 + n) else { break };
                    if !each(message) {
                        return Ok(());
                    }
                    data.drain(..5 + n);
                }
                taken += len as u32;
                if taken > WINDOW / 2 {
                    for stream in [0, STREAM] {
                        say(frame(WINDOW_UPDATE, 0, stream, &taken.to_be_bytes()));
                    }
                    taken = 0;
                }
                if flags & END_STREAM != 0 {
                    return Err(ErrorKind::UnexpectedEof.into());
                }
            }
            HEADERS | CONTINUATION => {
                last |= kind == HEADERS && flags & END_STREAM != 0;
                block.extend_from_slice(inside(&body, if kind == HEADERS { flags & (PADDED | PRIORITY) } else { 0 })?);
                if flags & END_HEADERS != 0 {
                    if last {
                        return match status(&block) {
                            Some(0) => Ok(()),
                            Some(code) => Err(refusal(code)),
                            None => Err(ErrorKind::InvalidData.into()),
                        };
                    }
                    block.clear();
                }
            }
            SETTINGS if flags & ACK == 0 => say(frame(SETTINGS, ACK, 0, &[])),
            PING if flags & ACK == 0 => say(frame(PING, ACK, 0, &body)),
            RESET | GO_AWAY => return Err(ErrorKind::ConnectionReset.into()),
            _ => {}
        }
    }
}

// gRPC's codes that mean something to whoever asked.
fn refusal(code: u32) -> Error {
    match code {
        5 => ErrorKind::NotFound.into(),
        12 => ErrorKind::Unsupported.into(),
        _ => Error::other(format!("BuildKit refused with code {code}")),
    }
}

/// A frame's content without its padding and priority.
fn inside(body: &[u8], flags: u8) -> Result<&[u8]> {
    let (mut from, mut to) = (0, body.len());
    if flags & PADDED != 0 {
        from = 1;
        to = to.saturating_sub(*body.first().unwrap_or(&0) as usize);
    }
    if flags & PRIORITY != 0 {
        from += 5;
    }
    body.get(from..to).ok_or(ErrorKind::InvalidData.into())
}

/// The `grpc-status` among the last headers. Its name is squeezed in the way HTTP/2 does, always into the
/// same bytes, and a number this short never is.
fn status(mut block: &[u8]) -> Option<u32> {
    const SQUEEZED: [u8; 8] = [0x9a, 0xca, 0xc8, 0xb2, 0x12, 0x34, 0xda, 0x8f];
    while let Some(first) = block.first() {
        // What the first bits of a header say, and how many are left for a number.
        let (bits, value) = match first {
            0x80.. => (7, false),
            0x40.. => (6, true),
            0x20.. => (5, false),
            _ => (4, true),
        };
        let index = integer(&mut block, bits)?;
        if !value {
            continue;
        }
        let name = if index == 0 { string(&mut block)? } else { &[] };
        let value = string(&mut block)?;
        if name == SQUEEZED || name == b"grpc-status" {
            return std::str::from_utf8(value).ok()?.parse().ok();
        }
    }
    None
}

fn integer(b: &mut &[u8], bits: u32) -> Option<usize> {
    let most = (1usize << bits) - 1;
    let mut n = *b.first()? as usize & most;
    *b = &b[1..];
    if n < most {
        return Some(n);
    }
    for shift in (0..28).step_by(7) {
        let next = *b.first()? as usize;
        *b = &b[1..];
        n += (next & 127) << shift;
        if next < 128 {
            return Some(n);
        }
    }
    None
}

fn string<'a>(b: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = integer(b, 7)?;
    let (s, rest) = b.split_at_checked(n)?;
    *b = rest;
    Some(s)
}

/// What's in a field of a message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

impl<'a> Field<'a> {
    pub fn number(self) -> u64 {
        if let Field::Number(n) = self { n } else { 0 }
    }

    pub fn bytes(self) -> &'a [u8] {
        if let Field::Bytes(b) = self { b } else { &[] }
    }

    pub fn text(self) -> String {
        String::from_utf8_lossy(self.bytes()).into_owned()
    }
}

/// The fields of a message, each with its number. Ends early if it makes no sense.
pub fn fields(mut m: &[u8]) -> impl Iterator<Item = (u64, Field<'_>)> {
    std::iter::from_fn(move || {
        let key = varint(&mut m)?;
        let mut take = |n: usize| {
            let (a, b) = m.split_at_checked(n)?;
            m = b;
            Some(a)
        };
        let field = match key & 7 {
            1 => Field::Bytes(take(8)?),
            5 => Field::Bytes(take(4)?),
            0 => Field::Number(varint(&mut m)?),
            2 => {
                let n = varint(&mut m)? as usize;
                let (a, b) = m.split_at_checked(n)?;
                m = b;
                Field::Bytes(a)
            }
            _ => return None,
        };
        Some((key >> 3, field))
    })
}

fn varint(m: &mut &[u8]) -> Option<u64> {
    let mut n = 0;
    for shift in (0..64).step_by(7) {
        let b = *m.first()?;
        *m = &m[1..];
        n |= ((b & 127) as u64) << shift;
        if b < 128 {
            return Some(n);
        }
    }
    None
}

/// A text as a field of a request. Field numbers here are below 16 and texts below 16 KB.
pub fn text(field: u8, s: &str) -> Vec<u8> {
    let n = s.len();
    let len = if n < 128 { vec![n as u8] } else { vec![n as u8 | 128, (n >> 7) as u8] };
    [&[field << 3 | 2], &len[..], s.as_bytes()].concat()
}

/// A flag that's set, as a field of a request.
pub fn flag(field: u8) -> Vec<u8> {
    vec![field << 3, 1]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    // As Docker 29.5 sent them.
    const FIRST: &str = "20880f108b1d75d0620d263d4c4d656400854d833505b388c565645b72469b5100854d833505b389c565645b415081cc5f00854d833505b391c565645b72469b50b5f2a466a10b5d355f";
    const FINE: &str = "00889acac8b21234da8f0130";
    const NO_SUCH_BUILD: &str = "00899acac8b5254207317f91a8ea22d24ea743c6a54745a49e3b4d449f00889acac8b21234da8f0135";
    const NO_SUCH_METHOD: &str = "00899acac8b5254207317fa9b6aeb51fc54a5254ce7914d27acaa4a7b14416cee62154a4f1fa5e3b4d449d4c95fb857bc7a9361e8f00889acac8b21234da8f023132";

    fn answer(frames: &[Vec<u8>]) -> (Result<()>, Vec<Vec<u8>>, Vec<u8>) {
        let (mut got, mut said) = (Vec::new(), Vec::new());
        let r = converse(&mut &frames.concat()[..], &mut said, &mut |m| {
            got.push(m.to_vec());
            true
        });
        (r, got, said)
    }

    #[test]
    fn the_last_headers_say_how_it_went() {
        assert_eq!([FIRST, FINE, NO_SUCH_BUILD, NO_SUCH_METHOD].map(|h| status(&hex(h))), [None, Some(0), Some(5), Some(12)]);
        assert_eq!(status(&header("grpc-status", "7")), Some(7));
        // Cut short anywhere, it mustn't panic.
        for n in 0..hex(NO_SUCH_METHOD).len() {
            assert_ne!(status(&hex(NO_SUCH_METHOD)[..n]), Some(12));
        }
    }

    #[test]
    fn messages_arrive_whole_however_they_are_cut() {
        let long = vec![7u8; 40_000];
        let sent = [&[0, 0, 0, 0, 2, 1, 2][..], &[0], &40_000u32.to_be_bytes(), &long, &[0; 5]].concat();
        for piece in [1, 3, 16_384] {
            let mut frames = vec![frame(SETTINGS, 0, 0, &[]), frame(HEADERS, END_HEADERS, 1, &hex(FIRST)), frame(PING, 0, 0, &[9; 8])];
            frames.extend(sent.chunks(piece).map(|c| frame(DATA, 0, 1, c)));
            frames.push(frame(HEADERS, END_HEADERS | END_STREAM, 1, &hex(FINE)));
            let (r, got, said) = answer(&frames);
            assert!(r.is_ok() && got == [vec![1, 2], long.clone(), vec![]]);
            assert_eq!(said, [frame(SETTINGS, ACK, 0, &[]), frame(PING, ACK, 0, &[9; 8])].concat());
        }
    }

    #[test]
    fn a_whole_answer_counts_though_the_other_side_has_gone() {
        struct Gone;
        impl Write for Gone {
            fn write(&mut self, _: &[u8]) -> Result<usize> {
                Err(ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let frames = [frame(SETTINGS, 0, 0, &[]), frame(DATA, 0, 1, &[0, 0, 0, 0, 1, 7]), frame(HEADERS, END_HEADERS | END_STREAM, 1, &hex(FINE))].concat();
        let mut got = Vec::new();
        let r = converse(&mut &frames[..], &mut Gone, &mut |m| {
            got.extend_from_slice(m);
            true
        });
        assert!(r.is_ok() && got == [7]);
    }

    #[test]
    fn whatever_goes_wrong_is_an_error() {
        let kind = |frames: &[Vec<u8>]| answer(frames).0.unwrap_err().kind();
        let end = END_HEADERS | END_STREAM;
        assert_eq!(kind(&[frame(HEADERS, end, 1, &hex(NO_SUCH_BUILD))]), ErrorKind::NotFound);
        assert_eq!(kind(&[frame(HEADERS, end, 1, &hex(NO_SUCH_METHOD))]), ErrorKind::Unsupported);
        assert_eq!(kind(&[frame(RESET, 0, 1, &[0; 4])]), ErrorKind::ConnectionReset);
        assert_eq!(kind(&[frame(DATA, 0, 1, &[0, 0, 0, 0, 9])]), ErrorKind::UnexpectedEof);
        assert_eq!(kind(&[frame(DATA, 0, 1, &[0, 255, 255, 255, 255])]), ErrorKind::InvalidData);
        assert_eq!(kind(&[vec![255; 9]]), ErrorKind::InvalidData);
        // Long headers come in two frames, and padding isn't part of them.
        let (a, b) = (hex(NO_SUCH_BUILD), 20);
        assert_eq!(kind(&[frame(HEADERS, END_STREAM, 1, &a[..b]), frame(CONTINUATION, END_HEADERS, 1, &a[b..])]), ErrorKind::NotFound);
        let padded = [&[3][..], &[0; 5], &a, &[0; 3]].concat();
        assert_eq!(kind(&[frame(HEADERS, end | PADDED | PRIORITY, 1, &padded)]), ErrorKind::NotFound);
    }

    #[test]
    fn fields_of_a_message() {
        let m = [text(1, "abc"), flag(3), vec![0x20, 0xac, 0x02], text(5, &"x".repeat(300)), vec![0x31, 1, 2, 3, 4, 5, 6, 7, 8, 0x3d, 1, 2, 3, 4]].concat();
        let got: Vec<_> = fields(&m).collect();
        assert_eq!(got[..3], [(1, Field::Bytes(b"abc")), (3, Field::Number(1)), (4, Field::Number(300))]);
        assert_eq!((got[3].1.bytes().len(), got.len(), got[5]), (300, 6, (7, Field::Bytes(&[1, 2, 3, 4]))));
        for n in 0..m.len() {
            assert!(fields(&m[..n]).count() < 6);
        }
    }

    #[test]
    fn a_pulled_cord_ends_the_call() {
        let (a, b) = UnixStream::pair().unwrap();
        let cord = Cord::default();
        let tied = cord.tie();
        tied.hold(&a).unwrap();
        drop(cord);
        assert!(tied.hold(&a).is_err(), "it can't begin after that either");
        assert_eq!((&b).read(&mut [0; 1]).unwrap(), 0, "the other side sees the end");
    }
}
