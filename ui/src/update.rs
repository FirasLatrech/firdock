//! Updates, the same way as Firkit: the app reads a release feed written by scripts/release.sh, offers
//! the new version, and installs it by swapping the app bundle and relaunching.
//! Every download must match its SHA-256 and carry a signature from the release key
//! (`release/update-key.pub.pem`); anything else is refused. The previous version is kept for a rollback.
//! The engine keeps running through an update and moves to the new version the next time it restarts.
//! Everything here blocks: call it off the UI thread.
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Only updates signed with the private half of this key install.
const PUBLIC_KEY: &str = include_str!("../../release/update-key.pub.pem");
/// How often to look for updates while the window is open.
pub const EVERY: Duration = Duration::from_secs(6 * 3600);

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub critical: bool,
    file: String,
    sha256: String,
    signature: String,
}

#[derive(Default, Clone, PartialEq)]
pub enum Status {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Installing,
    Failed(String),
}

#[derive(Default)]
pub struct Updater {
    pub status: Status,
    /// "Later" on the card: hidden until a newer version shows up.
    pub dismissed: Option<String>,
    /// Shown once after an update: (version, notes).
    pub whats_new: Option<(String, String)>,
}

pub fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The feed: `FIRDOCK_UPDATE_FEED` at run time, then `FIRDOCK_FEED` from the build, then this repo's
/// `dist/` (local trial releases). An http(s) URL or a file:// folder holding `stable.json`.
pub fn feed() -> String {
    std::env::var("FIRDOCK_UPDATE_FEED")
        .ok()
        .or(option_env!("FIRDOCK_FEED").map(String::from))
        .unwrap_or_else(|| concat!("file://", env!("CARGO_MANIFEST_DIR"), "/../dist").to_string())
        .trim_end_matches('/')
        .to_string()
}

/// "0.4.10" → (0, 4, 10), for comparing.
fn semver(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.split('.').map(|part| {
        if !part.bytes().all(|b| b.is_ascii_digit()) || (part.starts_with('0') && part.len() > 1) {
            return None;
        }
        part.parse().ok()
    });
    let version = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(version)
}

fn fetch(url: &str, max_secs: u32) -> Option<Vec<u8>> {
    let out = Command::new("curl").args(["-sfL", "--max-time", &max_secs.to_string(), url]).stderr(Stdio::null()).output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// The release on the feed, if it is newer than this build.
pub fn check() -> Result<Option<Release>, String> {
    let body = fetch(&format!("{}/stable.json", feed()), 15).ok_or("Couldn't reach the update feed.")?;
    parse_feed(&body, current())
}

/// Only a complete feed can tell the user they're up to date.
fn parse_feed(body: &[u8], installed: &str) -> Result<Option<Release>, String> {
    let v: Value = serde_json::from_slice(body).map_err(|_| "The update feed is unreadable.".to_string())?;
    let invalid = "The update feed is incomplete or invalid. Try again later.";
    let version = v["version"].as_str().ok_or(invalid)?.trim();
    let version = version.strip_prefix('v').unwrap_or(version);
    let latest = semver(version).ok_or(invalid)?;
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let r = Release { version: version.into(), notes: s("notes"), critical: v["critical"].as_bool() == Some(true), file: s("file"), sha256: s("sha256"), signature: s("signature") };
    if v.get("channel").is_some_and(|c| c != "stable")
        || v.get("critical").is_some_and(|c| !c.is_boolean())
        || !r.file.ends_with(".zip")
        || !r.file.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        || r.sha256.len() != 64
        || !r.sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || r.signature.trim().is_empty()
    {
        return Err(invalid.into());
    }
    Ok((latest > semver(installed).ok_or("Unknown installed version.")?).then_some(r))
}

/// The running Firdock.app, if this is the daily app. Firdock Dev and `cargo run` never update themselves.
pub fn running_app() -> Option<PathBuf> {
    if !crate::channel::stable() {
        return None;
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).map(Path::to_path_buf)
}

fn updates_dir() -> PathBuf {
    PathBuf::from(crate::channel::home()).join("updates")
}

/// The version kept from before the last update, for "Roll back".
pub fn previous() -> Option<(PathBuf, String)> {
    let app = updates_dir().join("previous/Firdock.app");
    let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).ok()?;
    let v = plist.split("<key>CFBundleShortVersionString</key><string>").nth(1)?.split('<').next()?.to_string();
    Some((app, v))
}

fn run(cmd: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(cmd).args(args).output().map_err(|e| format!("{cmd}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!("{cmd} failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Where the app can't replace itself, and what to do about it.
fn writable_place(app: &Path) -> Result<(), String> {
    let p = app.to_string_lossy();
    if p.contains("/AppTranslocation/") || p.starts_with("/Volumes/") {
        return Err("Move Firdock to Applications and open it from there, then update.".into());
    }
    Ok(())
}

/// Downloads, verifies and unpacks `r`; returns the new Firdock.app ready to swap in.
pub fn prepare(r: &Release) -> Result<PathBuf, String> {
    let app = running_app().ok_or("This is Firdock Dev, which never updates itself.")?;
    writable_place(&app)?;
    let dir = updates_dir();
    let staging = dir.join("staging");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    if r.file.contains('/') || r.file.is_empty() {
        return Err("The update feed names an invalid file.".into());
    }
    let zip = dir.join(&r.file);
    let zip_s = zip.to_string_lossy().to_string();
    let url = format!("{}/{}", feed(), r.file);
    run("curl", &["-sfL", "--max-time", "1800", "-o", &zip_s, &url]).map_err(|_| "The download failed.".to_string())?;
    let result = (|| {
        // 1. The bytes are the ones the feed describes.
        let sha = run("shasum", &["-a", "256", &zip_s])?;
        if sha.split_whitespace().next() != Some(r.sha256.as_str()) {
            return Err("The download doesn't match the release (checksum).".to_string());
        }
        // 2. The release was signed with Firdock's release key.
        let (key, sig) = (dir.join("update-key.pub.pem"), dir.join("update.sig"));
        std::fs::write(&key, PUBLIC_KEY).map_err(|e| e.to_string())?;
        let mut decode = Command::new("base64").args(["-D", "-o", &sig.to_string_lossy()]).stdin(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut decode.stdin.take().ok_or("base64")?, r.signature.as_bytes()).map_err(|e| e.to_string())?;
        decode.wait().map_err(|e| e.to_string())?;
        run("/usr/bin/openssl", &["dgst", "-sha256", "-verify", &key.to_string_lossy(), "-signature", &sig.to_string_lossy(), &zip_s])
            .map_err(|_| "The update isn't signed by Firdock's release key, so it won't be installed.".to_string())?;
        // 3. It unpacks to an intact app of the announced version.
        run("ditto", &["-x", "-k", &zip_s, &staging.to_string_lossy()])?;
        let new = staging.join("Firdock.app");
        run("codesign", &["--verify", "--deep", "--strict", &new.to_string_lossy()]).map_err(|_| "The app inside the update is damaged.".to_string())?;
        let plist = std::fs::read_to_string(new.join("Contents/Info.plist")).map_err(|e| e.to_string())?;
        if !plist.contains(&format!("<key>CFBundleShortVersionString</key><string>{}</string>", r.version)) {
            return Err("The update's version doesn't match the release.".to_string());
        }
        let _ = std::fs::write(dir.join("notes.txt"), format!("{}\n{}", r.version, r.notes));
        Ok(new)
    })();
    let _ = std::fs::remove_file(&zip);
    result
}

/// Puts `new` where the running app is, keeping the current one as "previous", then relaunches once
/// this process has quit. The caller quits right after.
pub fn swap_and_relaunch(new: &Path) -> Result<(), String> {
    let app = swap(new)?;
    relaunch(&app);
    Ok(())
}

/// Puts `new` where the running app is, keeping the current one as "previous". Returns the app's path.
fn swap(new: &Path) -> Result<PathBuf, String> {
    let app = running_app().ok_or("This is a development build, so it can't replace itself.")?;
    writable_place(&app)?;
    let previous = updates_dir().join("previous");
    let _ = std::fs::remove_dir_all(&previous);
    std::fs::create_dir_all(&previous).map_err(|e| e.to_string())?;
    // Renames keep the running app, the daemon and the VM's disk image intact: their files stay open.
    std::fs::rename(&app, previous.join("Firdock.app")).map_err(|e| format!("Couldn't move the current app aside: {e}"))?;
    let moved = std::fs::rename(new, &app).map_err(|e| e.to_string()).or_else(|_| run("ditto", &[&new.to_string_lossy(), &app.to_string_lossy()]).map(|_| ()));
    if let Err(e) = moved {
        let _ = std::fs::remove_dir_all(&app);
        let _ = std::fs::rename(previous.join("Firdock.app"), &app);
        return Err(format!("Couldn't install the update: {e}"));
    }
    Ok(app)
}

/// `Firdock --update`: the same check, verification and swap as the button, from a terminal.
pub fn command() -> i32 {
    match check() {
        Ok(None) => {
            println!("{} {} is the latest version.", crate::channel::name(), current());
            0
        }
        Ok(Some(r)) => match prepare(&r).and_then(|new| swap(&new)) {
            Ok(app) => {
                println!("Updated to {} at {}. Reopen the app to use it.", r.version, app.display());
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// Swaps the kept previous version back in and relaunches it.
pub fn roll_back() -> Result<(), String> {
    let (old, _) = previous().ok_or("There's no previous version to go back to.")?;
    let app = running_app().ok_or("This is a development build.")?;
    writable_place(&app)?;
    let parked = updates_dir().join("rolled-back.app");
    let _ = std::fs::remove_dir_all(&parked);
    std::fs::rename(&app, &parked).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&old, &app) {
        let _ = std::fs::rename(&parked, &app);
        return Err(e.to_string());
    }
    let _ = std::fs::remove_file(updates_dir().join("notes.txt"));
    relaunch(&app);
    Ok(())
}

/// Opens `app` once this process has exited (`open` would otherwise just focus this copy).
fn relaunch(app: &Path) {
    let env = std::env::var("FIRDOCK_HOME").map(|h| format!("--env FIRDOCK_HOME='{}' ", h.replace('\'', ""))).unwrap_or_default();
    let script = format!("while kill -0 {} 2>/dev/null; do sleep 0.2; done; open -n {env}\"$0\"", std::process::id());
    let _ = Command::new("/bin/sh").args(["-c", &script, &app.to_string_lossy()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// At launch: the notes of the version just installed, once.
pub fn take_whats_new() -> Option<(String, String)> {
    let path = updates_dir().join("notes.txt");
    let saved = std::fs::read_to_string(&path).ok()?;
    let (v, notes) = saved.split_once('\n')?;
    if v != current() {
        return None;
    }
    let _ = std::fs::remove_file(&path);
    Some((v.to_string(), notes.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn feed() -> Value {
        json!({"version":"0.1.10", "file":"Firdock-0.1.10.zip", "channel":"stable",
               "sha256":"c".repeat(64), "signature":"placeholder", "notes":"Fixes", "critical":true})
    }

    #[test]
    fn only_a_complete_feed_reports_current_or_newer() {
        let body = feed().to_string();
        for installed in ["0.1.10", "0.2.0"] {
            assert_eq!(parse_feed(body.as_bytes(), installed), Ok(None));
        }
        let release = parse_feed(body.as_bytes(), "0.1.9").unwrap().unwrap();
        assert_eq!(release.version, "0.1.10");
        assert!(release.critical);
        assert_eq!(release.notes, "Fixes");
    }

    #[test]
    fn a_bad_feed_never_says_up_to_date() {
        for body in ["", "{", "{}", "null", "[]", r#"{"version":"0.1.0"}"#] {
            assert!(parse_feed(body.as_bytes(), "0.1.10").is_err());
        }
        for (key, value) in [
            ("version", "1.2"), ("version", "1.x.1"), ("version", "1.2.3.4"), ("version", "0.01.0"),
            ("file", "../bad.zip"), ("file", ""), ("channel", "beta"), ("sha256", "abc"), ("signature", ""), ("critical", "true"),
        ] {
            let mut bad = feed();
            bad[key] = json!(value);
            assert!(parse_feed(bad.to_string().as_bytes(), "0.1.10").is_err(), "{key}={value}");
        }
    }
}
