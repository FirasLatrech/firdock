// When the VM ends and nobody asked it to, it's started again at once, so containers with a restart policy are back
// within seconds. If it keeps ending, something is wrong that another start won't change. Then it stays off.
use crate::log;
use std::time::UNIX_EPOCH;

/// When that happened, as the daemon hands it on to the next one: seconds since 1970, with commas.
pub const CRASHES: &str = "FIRDOCK_CRASHES";
/// And why, the last time.
pub const WHY: &str = "FIRDOCK_CRASHED_WHY";
const SOON: u64 = 10 * 60;
const MOST: usize = 3;
// How long `firdock status` mentions it, so whoever wonders why a container has stopped finds out.
const NEWS: u64 = 24 * 60 * 60;

fn seconds() -> u64 {
    UNIX_EPOCH.elapsed().unwrap_or_default().as_secs()
}

fn recent(crashes: &str, now: u64) -> Vec<u64> {
    crashes.split(',').filter_map(|t| t.parse().ok()).filter(|t| now.saturating_sub(*t) < SOON).collect()
}

/// What to put in `CRASHES` for the next start, or None if there shouldn't be one.
pub fn again() -> Option<String> {
    let now = seconds();
    let mut all = recent(&std::env::var(CRASHES).unwrap_or_default(), now);
    all.push(now);
    (all.len() < MOST).then(|| all.iter().map(u64::to_string).collect::<Vec<_>>().join(","))
}

pub fn gave_up(console_log: &str) -> String {
    let last = last_words(console_log).map(|w| format!(" The last time it said: {w}.")).unwrap_or_default();
    format!("the VM had to be started again {MOST} times within {} minutes, so it stays off now.{last} See {console_log}. To try again: firdock start", SOON / 60)
}

/// If this VM is there because something happened to the one before it.
pub fn news(console_log: &str) -> Option<String> {
    let at = std::env::var(CRASHES).ok()?.rsplit(',').next()?.parse::<u64>().ok()?;
    let why = std::env::var(WHY).unwrap_or_default();
    // Its log is put aside when the new one starts, which is about to happen.
    let old = log::old(console_log);
    let last = last_words(console_log).map(|w| format!(" The old one said: {w}.")).unwrap_or_default();
    (seconds().saturating_sub(at) < NEWS)
        .then(|| format!("A new VM was started at {}, because {why}. Containers without a restart policy stay stopped.{last} See {old}", log::at(at, "%H:%M")))
}

/// What the VM's console says about why it ended.
pub fn last_words(console_log: &str) -> Option<String> {
    let text = String::from_utf8_lossy(&std::fs::read(console_log).ok()?).into_owned();
    let said = |l: &str| ["firdock-init: ", "Kernel panic - not syncing: "].iter().find_map(|w| Some(l.split_once(w)?.1.trim().trim_end_matches('.').to_string()));
    text.lines().rev().find_map(said)
}

/// Whether Linux is still looking through the disk before it starts.
pub fn is_checking(console_log: &str) -> bool {
    let text = String::from_utf8_lossy(&std::fs::read(console_log).unwrap_or_default()).into_owned();
    // The end of a check is told with numbers: "firdock-data: 631/4194304 files (0.8% non-contiguous), ...".
    let begins = ["check forced", "Pass 1: "].iter().filter_map(|w| text.rfind(w)).max();
    begins.is_some_and(|at| !text[at..].contains(" files (") && !text[at..].contains("firdock-init: "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_crashes_in_a_row_count() {
        assert!(recent("", 5000).is_empty());
        assert_eq!(recent("100,4900,x,4990", 5000), [4900, 4990]);
    }

    #[test]
    fn the_console_says_why() {
        let path = std::env::temp_dir().join(format!("firdock-words-{}.log", std::process::id())).display().to_string();
        std::fs::write(&path, "agent: x\r\n[  1.2] Kernel panic - not syncing: sysrq triggered crash\r\n[  1.3] CPU: 1\r\n").unwrap();
        assert_eq!(last_words(&path).as_deref(), Some("sysrq triggered crash"));
        std::fs::write(&path, "firdock-init: the data disk has errors. Your data has not been changed.\r\n").unwrap();
        assert_eq!(last_words(&path).as_deref(), Some("the data disk has errors. Your data has not been changed"));
        std::fs::write(&path, "all is well\n").unwrap();
        assert_eq!(last_words(&path), None);
        let check = "firdock-data: recovering journal\nfirdock-data contains a file system with errors, check forced.\n";
        assert!(!is_checking(&path));
        std::fs::write(&path, check).unwrap();
        assert!(is_checking(&path));
        std::fs::write(&path, format!("{check}firdock-data: 631/4194304 files (0.8% non-contiguous), 565283/16777216 blocks\n")).unwrap();
        assert!(!is_checking(&path));
        std::fs::remove_file(path).unwrap();
    }
}
