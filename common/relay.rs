// Joins two streams: `relay` for ordinary sockets, `tunnel` for a connection that crosses the VM's vsock.
//
// macOS serves every vsock connection of a VM from one queue, so when one connection isn't read, all of
// them stop: a single paused download would freeze Docker and every forwarded port. Each side of a tunnel
// therefore always reads, holding at most WINDOW bytes, and the sender waits until they've been delivered.
#![allow(dead_code)]

use std::future::{ready, Future, Ready};
use std::io::{Error, ErrorKind, Result};
use tokio::io::{split, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Mutex, Notify, Semaphore};

// Most connections are small and many can be open, so a buffer starts small and grows only while the
// data keeps filling it.
const MIN_BUF: usize = 8 * 1024;
const MAX_BUF: usize = 256 * 1024;
const WINDOW: usize = 1024 * 1024;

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
        let mut taken = 0;
        while let Some(data) = rx.recv().await {
            taken += data.len();
            pw.write_all(&told(data).await?).await?;
            // Often enough that a busy sender never waits, without answering every small message.
            if taken >= WINDOW / 4 {
                // The other side may have finished and gone. The rest of its data still has to arrive.
                let _ = lw.lock().await.write_all(&head(TAKEN, taken)).await;
                taken = 0;
            }
        }
        let r = pw.shutdown().await;
        delivered.notify_one();
        r
    };
    tokio::select! {
        r = async { tokio::try_join!(send, deliver) } => r.map(|_| ()),
        r = receive => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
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

    #[tokio::test]
    async fn garbage_ends_the_tunnel() {
        let ((_a, a2), (l, mut wire)) = (duplex(4096), duplex(4096));
        let t = tokio::spawn(tunnel(a2, l, at_once, as_is));
        wire.write_all(&head(DATA, usize::MAX >> 33)).await.unwrap();
        assert!(timeout(SOON, t).await.unwrap().unwrap().is_err());
    }
}
