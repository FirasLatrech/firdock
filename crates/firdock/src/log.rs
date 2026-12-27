// The daemon's two logs: what it says itself, and what the VM's console says. The first one goes on through
// restarts, so it tells when each line was written. Neither grows without end.
use std::fmt::Arguments;
use std::fs::{File, OpenOptions};
use std::io::{Result, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const MOST: u64 = 2 * 1024 * 1024;

/// Whether this process is the daemon. What a command says has no time in front.
static DAEMON: AtomicBool = AtomicBool::new(false);

/// From here on this process is the daemon. An older version may have opened its log in a way that `shorten`
/// can't deal with.
pub fn of_daemon() {
    DAEMON.store(true, Ordering::Relaxed);
    unsafe { libc::fcntl(2, libc::F_SETFL, libc::fcntl(2, libc::F_GETFL) | libc::O_APPEND) };
}

/// Every `eprintln!` of this program ends up here (main.rs).
pub fn line(text: Arguments) {
    // Not std's eprintln, which ends the program when the log can't be written, on a full disk for example.
    let mut out = std::io::stderr();
    let _ = match DAEMON.load(Ordering::Relaxed) {
        true => writeln!(out, "{} {text}", now("%Y-%m-%d %H:%M:%S")),
        false => writeln!(out, "{text}"),
    };
}

/// The time here and now, as `strftime` words it.
pub fn now(format: &str) -> String {
    let secs = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_secs();
    at(secs, format)
}

pub fn at(secs: u64, format: &str) -> String {
    let format = std::ffi::CString::new(format).unwrap_or_default();
    let mut text = [0u8; 64];
    let n = unsafe {
        let mut tm = std::mem::zeroed();
        libc::localtime_r(&(secs as libc::time_t), &mut tm);
        libc::strftime(text.as_mut_ptr().cast(), text.len(), format.as_ptr(), &tm)
    };
    String::from_utf8_lossy(&text[..n]).into_owned()
}

/// The error the daemon ended with and the time, if that's the last thing in its log after `from`.
pub fn ended_with(path: &str, from: u64) -> Option<(String, String)> {
    let log = std::fs::read(path).ok()?;
    let new = String::from_utf8_lossy(log.get(from as usize..).unwrap_or(&log));
    let (before, error) = new.trim_end().rsplit_once(" firdock: ")?;
    let has_time = |l: &str| matches!(l.as_bytes(), [_, _, _, _, b'-', _, _, b'-', _, _, b' ', _, _, b':', ..]);
    let over = error.lines().skip(1).any(has_time);
    (!over).then(|| (before.lines().last().unwrap_or("").to_string(), error.to_string()))
}

/// Opens a log to go on writing at its end, wherever that is by then: `shorten` moves it.
pub fn open(path: &str) -> Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// "console.log" becomes "console.old.log".
pub fn old(path: &str) -> String {
    Path::new(path).with_extension("old.log").display().to_string()
}

/// Puts what a log has aside once it's too long. Whoever writes to it needn't know.
pub fn shorten(path: &str) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MOST) {
        // On a full disk the copy fails, and what matters then is that the log gets shorter.
        let _ = std::fs::copy(path, old(path));
        let _ = OpenOptions::new().write(true).open(path).and_then(|f| f.set_len(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_long_log_is_put_aside_and_goes_on() {
        let path = std::env::temp_dir().join(format!("firdock-log-{}.log", std::process::id())).display().to_string();
        let mut log = open(&path).unwrap();
        log.write_all(b"short\n").unwrap();
        shorten(&path);
        assert_eq!(std::fs::read(&path).unwrap(), b"short\n");
        log.write_all(&vec![b'x'; MOST as usize]).unwrap();
        shorten(&path);
        // The one who writes still has the same file open.
        log.write_all(b"next\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"next\n");
        assert!(std::fs::read(old(&path)).unwrap().starts_with(b"short\nxxx"));
        std::fs::remove_file(old(&path)).unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_last_error_is_found() {
        let path = std::env::temp_dir().join(format!("firdock-end-{}.log", std::process::id())).display().to_string();
        let ended = |log: &str, from| {
            std::fs::write(&path, log).unwrap();
            ended_with(&path, from)
        };
        let two = "2026-12-27 09:00:00 VM started\n2026-12-27 09:00:01 firdock: it broke.\nDo this.\n";
        assert_eq!(ended(two, 0), Some(("2026-12-27 09:00:01".into(), "it broke.\nDo this.".into())));
        assert_eq!(ended(two, two.len() as u64), None, "that was an earlier time");
        assert_eq!(ended(&format!("{two}2026-12-27 10:00:00 VM started\n"), 0), None, "it has run since");
        assert_eq!(ended("", 0), None);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(ended_with(&path, 0), None);
    }

    #[test]
    fn times_are_readable() {
        assert_eq!(at(86400 * 200, "%Y"), "1970");
        assert_eq!(now("%Y-%m-%d %H:%M:%S").len(), 19);
    }
}
