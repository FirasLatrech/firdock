// Joins two streams: `relay` for ordinary sockets, `tunnel` for a connection that crosses the VM's vsock.
//
// macOS serves every vsock connection of a VM from one queue, so when one connection isn't read, all of
// them stop: a single paused download would freeze Docker and every forwarded port. Each side of a tunnel
// therefore always reads, holding at most WINDOW bytes, and the sender waits until they've been delivered.
#![allow(dead_code)]

use std::future::{ready, Future, Ready};
use std::io::{Error, ErrorKind, Result};
use tokio::io::{split, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{mpsc, Mutex, Notify, Semaphore};
use tokio::time::{Duration, Instant};

// Most connections are small and many can be open, so a buffer starts small and grows only while the
// data keeps filling it.
const MIN_BUF: usize = 8 * 1024;
const MAX_BUF: usize = 256 * 1024;
const WINDOW: usize = 1024 * 1024;
// UDP says nothing when it's over.
const UDP_QUIET: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });

// A frame is its kind, a length and, for DATA, that many bytes.
const HEAD: usize = 5;
const DATA: u8 = 0;
/// The other side has delivered this many bytes, so as many more may be sent.
const TAKEN: u8 = 1;
const END: u8 = 2;

fn head(kind: u8, n: usize) -> [u8; HEAD] {
    let n = (n as u32).to_be_bytes();
    [kind, n[0], n[1], n[2], n[3]]
}

/// Nothing has to happen before the data goes on.
pub fn at_once(_: &[u8]) -> Ready<Result<()>> {
    ready(Ok(()))
}

/// The data goes on as it is.
pub fn as_is(data: Vec<u8>) -> Ready<Result<Vec<u8>>> {
    ready(Ok(data))
}

/// Copies one way, then tells the other side that no more is coming.
async fn copy<R, W, F>(mut r: R, mut w: W, mut seen: impl FnMut(&[u8]) -> F) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    F: Future<Output = Result<()>>,
{
    let mut buf = vec![0u8; MIN_BUF];
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            // The other direction may still have data to send.
            return w.shutdown().await;
        }
        seen(&buf[..n]).await?;
        w.write_all(&buf[..n]).await?;
        if n == buf.len() && n < MAX_BUF {
            buf = vec![0u8; n * 2];
        }
    }
}

/// Joins two sockets. Everything read from `a` goes on once `seen`, which gets it first, is done. What comes
/// from `b` goes through `told`, which may change it.
pub async fn relay<A, B, F, G>(a: A, b: B, seen: impl FnMut(&[u8]) -> F, mut told: impl FnMut(Vec<u8>) -> G) -> Result<()>
where
    A: AsyncRead + AsyncWrite,
    B: AsyncRead + AsyncWrite,
    F: Future<Output = Result<()>>,
    G: Future<Output = Result<Vec<u8>>>,
{
    let ((ar, mut aw), (mut br, bw)) = (split(a), split(b));
    let back = async {
        let mut buf = vec![0u8; MIN_BUF];
        loop {
            let n = br.read(&mut buf).await?;
            if n == 0 {
                return aw.shutdown().await;
            }
            aw.write_all(&told(buf[..n].to_vec()).await?).await?;
            if n == buf.len() && n < MAX_BUF {
                buf = vec![0u8; n * 2];
            }
        }
    };
    tokio::try_join!(copy(ar, bw, seen), back).map(|_| ())
}

/// Like `relay`, for a `link` whose other end is a tunnel too.
pub async fn tunnel<P, L, F, G>(plain: P, link: L, mut seen: impl FnMut(&[u8]) -> F, mut told: impl FnMut(Vec<u8>) -> G) -> Result<()>
where
    P: AsyncRead + AsyncWrite,
    L: AsyncRead + AsyncWrite,
    F: Future<Output = Result<()>>,
    G: Future<Output = Result<Vec<u8>>>,
{
    let ((mut pr, mut pw), (lr, lw)) = (split(plain), split(link));
    let mut lr = BufReader::with_capacity(MIN_BUF, lr);
    let lw = Mutex::new(lw);
    let window = Semaphore::new(WINDOW);
    // Never holds more than WINDOW bytes, because the other side waits.
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let delivered = Notify::new();

    let send = async {
        let mut buf = vec![0u8; HEAD + MIN_BUF];
        loop {
            let n = pr.read(&mut buf[HEAD..]).await?;
            if n == 0 {
                return lw.lock().await.write_all(&head(END, 0)).await;
            }
            seen(&buf[HEAD..HEAD + n]).await?;
            window.acquire_many(n as u32).await.map_err(Error::other)?.forget();
            buf[..HEAD].copy_from_slice(&head(DATA, n));
            lw.lock().await.write_all(&buf[..HEAD + n]).await?;
            if HEAD + n == buf.len() && n < MAX_BUF {
                buf = vec![0u8; HEAD + n * 2];
            }
        }
    };
    let receive = async {
        let mut tx = Some(tx);
        loop {
            let mut h = [0u8; HEAD];
            if let Err(e) = lr.read_exact(&mut h).await {
                if tx.is_some() {
                    return Err(e);
                }
                // The other side is done and gone. What it sent may still be on its way out.
                delivered.notified().await;
                return Ok(());
            }
            let n = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
            match (h[0], &tx) {
                (DATA, Some(tx)) if n <= MAX_BUF => {
                    let mut data = vec![0u8; n];
                    lr.read_exact(&mut data).await?;
                    let _ = tx.send(data);
                }
                (TAKEN, _) if n <= WINDOW => window.add_permits(n),
                (END, _) => tx = None,
                _ => return Err(ErrorKind::InvalidData.into()),
            }
        }
    };
    let deliver = async {
        let (mut taken, mut wanted) = (0, true);
        while let Some(data) = rx.recv().await {
            taken += data.len();
            let data = told(data).await?;
            // Who takes no more may still have something to say: an error, before all of an upload has arrived.
            wanted = wanted && pw.write_all(&data).await.is_ok();
            // Often enough that a busy sender never waits, without answering every small message.
            if taken >= WINDOW / 4 {
                // The other side may have finished and gone. The rest of its data still has to arrive.
                let _ = lw.lock().await.write_all(&head(TAKEN, taken)).await;
                taken = 0;
            }
        }
        let r = if wanted { pw.shutdown().await } else { Ok(()) };
        delivered.notify_one();
        r
    };
    tokio::select! {
        r = async { tokio::try_join!(send, deliver) } => r.map(|_| ()),
        r = receive => r,
    }
}

/// A tunnel for a TCP connection. If it breaks, the program at this end hears about that. Otherwise it would
/// take what has arrived so far for everything there was.
pub async fn tunnel_tcp<L: AsyncRead + AsyncWrite>(mut c: TcpStream, link: L) {
    let _ = c.set_nodelay(true);
    if tunnel(&mut c, link, at_once, as_is).await.is_err() {
        let _ = c.set_zero_linger();
    }
}

// The next datagram, behind its length. The room for a large one is only taken here, not kept by every flow.
fn datagram(socket: &UdpSocket) -> Result<Option<Vec<u8>>> {
    let mut buf = [0u8; 2 + u16::MAX as usize];
    match socket.try_recv(&mut buf[2..]) {
        Ok(n) => {
            buf[..2].copy_from_slice(&(n as u16).to_be_bytes());
            Ok(Some(buf[..2 + n].to_vec()))
        }
        // Whoever listened there may come back.
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::ConnectionRefused) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Joins a connected UDP socket and a link to another one, until both have been quiet for a while.
pub async fn datagrams<L: AsyncRead + AsyncWrite>(socket: UdpSocket, link: L) {
    let (mut lr, mut lw) = split(link);
    let last = std::sync::Mutex::new(Instant::now());
    let seen = || *last.lock().unwrap() = Instant::now();
    let there = async {
        while let Ok(n) = lr.read_u16().await {
            let mut data = vec![0; n as usize];
            if lr.read_exact(&mut data).await.is_err() {
                return;
            }
            seen();
            // It can get lost, like any datagram.
            let _ = socket.send(&data).await;
        }
    };
    let back = async {
        while socket.readable().await.is_ok() {
            match datagram(&socket) {
                Ok(Some(data)) if lw.write_all(&data).await.is_ok() => seen(),
                Ok(None) => {}
                _ => return,
            }
        }
    };
    tokio::select! {
        _ = there => {}
        _ = back => {}
        _ = quiet(&last) => {}
    }
}

/// Waits until nothing has been seen for a while, which is all there is to tell that a UDP flow has ended.
pub async fn quiet(last: &std::sync::Mutex<Instant>) {
    loop {
        let left = UDP_QUIET.saturating_sub(last.lock().unwrap().elapsed());
        if left.is_zero() {
            return;
        }
        tokio::time::sleep(left).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, DuplexStream};
    use tokio::time::timeout;

    const SOON: Duration = Duration::from_secs(10);

    // Two tunnels over one link, as on the Mac and in the VM.
    fn pair(link: usize) -> (DuplexStream, DuplexStream) {
        let ((a, a2), (b, b2), (l, l2)) = (duplex(4096), duplex(4096), duplex(link));
        tokio::spawn(tunnel(a2, l, at_once, as_is));
        tokio::spawn(tunnel(b2, l2, at_once, as_is));
        (a, b)
    }

    fn bytes(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 + i / 251) as u8).collect()
    }

    #[tokio::test]
    async fn carries_everything_and_half_closes() {
        let (mut a, mut b) = pair(65536);
        let sent = bytes(5_000_000);
        let expect = sent.clone();
        let reader = tokio::spawn(async move {
            let mut got = Vec::new();
            b.read_to_end(&mut got).await.unwrap();
            // The first direction has ended. This one must still work.
            b.write_all(b"thanks").await.unwrap();
            b.shutdown().await.unwrap();
            got
        });
        a.write_all(&sent).await.unwrap();
        a.shutdown().await.unwrap();
        let mut reply = Vec::new();
        timeout(SOON, a.read_to_end(&mut reply)).await.unwrap().unwrap();
        assert_eq!(reply, b"thanks");
        assert!(reader.await.unwrap() == expect);
    }

    #[tokio::test]
    async fn an_answer_arrives_though_nobody_read_the_question() {
        for size in [5, 3_000_000] {
            let (mut a, mut b) = pair(4096);
            tokio::spawn(async move {
                b.write_all(&bytes(2000)).await.unwrap();
                // Closed, with all of the question unread.
            });
            let (mut r, mut w) = split(&mut a);
            let ask = async {
                let _ = w.write_all(&vec![1; size]).await;
            };
            let mut answer = Vec::new();
            let (_, read) = timeout(SOON, async { tokio::join!(ask, r.read_to_end(&mut answer)) }).await.unwrap();
            assert!(read.is_ok() && answer == bytes(2000), "{size}: {} bytes of the answer", answer.len());
        }
    }

    #[tokio::test]
    async fn both_sides_can_send_before_reading() {
        let (a, b) = pair(4096);
        let run = |mut s: DuplexStream| async move {
            let (mut r, mut w) = split(&mut s);
            let data = bytes(3_000_000);
            let mut got = vec![0u8; data.len()];
            tokio::try_join!(w.write_all(&data), r.read_exact(&mut got)).unwrap();
            assert!(got == data);
        };
        timeout(SOON, async { tokio::join!(run(a), run(b)) }).await.unwrap();
    }

    #[tokio::test]
    async fn a_stuck_reader_never_stops_the_link_being_read() {
        let ((mut a, a2), (_stuck, b2)) = (duplex(4096), duplex(4096));
        let ((l, mut wire), (mut wire2, l2)) = (duplex(4096), duplex(4096));
        tokio::spawn(tunnel(a2, l, at_once, as_is));
        tokio::spawn(tunnel(b2, l2, at_once, as_is));
        // The queue all connections share: it only moves on once this one has been read.
        let moved = tokio::spawn(async move {
            let (mut n, mut buf) = (0, vec![0u8; 65536]);
            while let Ok(Ok(k @ 1..)) = timeout(Duration::from_millis(300), wire.read(&mut buf)).await {
                timeout(SOON, wire2.write_all(&buf[..k])).await.expect("the link stopped being read").unwrap();
                n += k;
            }
            n
        });
        let _ = timeout(Duration::from_millis(500), a.write_all(&bytes(8_000_000))).await;
        let n = moved.await.unwrap();
        assert!(n > WINDOW / 2 && n < WINDOW + WINDOW / 4, "sent {n} bytes to a reader that takes none");
    }

    #[tokio::test]
    async fn what_was_sent_arrives_after_the_sender_is_gone() {
        let (mut a, mut b) = pair(65536);
        let sent = bytes(600_000);
        let expect = sent.clone();
        // The reader is slow and has nothing to say, so the other side finishes long before it.
        b.shutdown().await.unwrap();
        tokio::spawn(async move {
            a.write_all(&sent).await.unwrap();
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut got = Vec::new();
        timeout(SOON, b.read_to_end(&mut got)).await.unwrap().unwrap();
        assert!(got == expect);
    }

    async fn udp() -> (UdpSocket, UdpSocket) {
        let (a, b) = (UdpSocket::bind("127.0.0.1:0").await.unwrap(), UdpSocket::bind("127.0.0.1:0").await.unwrap());
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();
        (a, b)
    }

    #[tokio::test]
    async fn datagrams_stay_whole_and_apart() {
        let ((a, a2), (b, b2), (l, l2)) = (udp().await, udp().await, duplex(100));
        tokio::spawn(datagrams(a2, l));
        let end = tokio::spawn(datagrams(b2, l2));
        let mut buf = vec![0; 70000];
        // The largest that macOS sends by default is 9216 bytes.
        for n in [1, 0, 1500, 9000, 3] {
            let sent = bytes(n);
            a.send(&sent).await.unwrap();
            let got = timeout(SOON, b.recv(&mut buf)).await.unwrap().unwrap();
            assert!(buf[..got] == sent, "{n} bytes became {got}");
            b.send(&sent).await.unwrap();
            assert_eq!(timeout(SOON, a.recv(&mut buf)).await.unwrap().unwrap(), n);
        }
        assert!(!end.is_finished());
    }

    #[tokio::test]
    async fn a_quiet_flow_ends() {
        let ((_a, a2), (l, _wire)) = (udp().await, duplex(100));
        let begin = Instant::now();
        timeout(SOON, datagrams(a2, l)).await.unwrap();
        assert!(begin.elapsed() >= UDP_QUIET);
    }

    #[tokio::test]
    async fn garbage_ends_the_tunnel() {
        let ((_a, a2), (l, mut wire)) = (duplex(4096), duplex(4096));
        let t = tokio::spawn(tunnel(a2, l, at_once, as_is));
        wire.write_all(&head(DATA, usize::MAX >> 33)).await.unwrap();
        assert!(timeout(SOON, t).await.unwrap().unwrap().is_err());
    }
}
