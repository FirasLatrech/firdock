//! Files, volumes and images in and out, as tars. Docker only opens a volume for a container, so one is made that
//! never starts, from an image with nothing in it. That works without a network, and for every kind of volume.
use crate::docker::{self, enc, Body, Fault, Reply};
use crate::work::{sentence, About, Done, Outcome, Problem, Progress, Report};
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Marks our helper containers, with the process that made them. The app doesn't list them.
pub const HELPER: &str = "dev.firdock.helper";
pub const EMPTY_IMAGE: &str = "firdock-helper:empty";
/// Where a helper has its volumes.
const FROM: &str = "/from";
const TO: &str = "/to";
/// How often a volume that isn't complete is deleted before giving up, each time after a longer pause.
const GOING: u64 = 10;

/// Keeps apart what's copied out at the same time.
static NTH: AtomicUsize = AtomicUsize::new(0);

/// What has files in it: a container, or a volume.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    Container(String),
    Volume(String),
}

/// A container that only exists to reach volumes. It goes when this does.
struct Helper(String);

impl Helper {
    fn new(volumes: &[(&str, &str)]) -> Result<Helper, Fault> {
        sweep();
        if docker::call("GET", &format!("/images/{EMPTY_IMAGE}/json"), None).is_err() {
            // The end of a tar is two empty blocks, and here that's all of it.
            let r = docker::request("POST", "/images/create?fromSrc=-&repo=firdock-helper&tag=empty", &[], Body::Tar(&mut [0u8; 1024].as_slice()), &Default::default())?;
            r.each_line(|_| {})?;
        }
        let mounts: Vec<Value> = volumes.iter().map(|(v, at)| json!({"Type": "volume", "Source": v, "Target": at, "ReadOnly": *at == FROM, "VolumeOptions": {"NoCopy": true}})).collect();
        let body = json!({"Image": EMPTY_IMAGE, "Cmd": ["-"], "NetworkDisabled": true, "Labels": {HELPER: std::process::id().to_string()}, "HostConfig": {"Mounts": mounts, "NetworkMode": "none"}});
        let made = docker::call("POST", "/containers/create", Some(&body))?;
        Ok(Helper(made["Id"].as_str().unwrap_or("").to_string()))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = docker::call("DELETE", &format!("/containers/{}?force=1", self.0), None);
        // Docker keeps it as long as another helper needs it.
        let _ = docker::call("DELETE", &format!("/images/{EMPTY_IMAGE}"), None);
    }
}

/// Removes helpers whose app was closed or crashed before it could.
fn sweep() {
    let filters = enc(&json!({"label": [HELPER]}).to_string());
    let left = docker::call("GET", &format!("/containers/json?all=1&filters={filters}"), None).unwrap_or_default();
    for c in left.as_array().into_iter().flatten() {
        let alive = c["Labels"][HELPER].as_str().and_then(|p| p.parse::<i32>().ok()).is_some_and(|p| unsafe { libc::kill(p, 0) } == 0);
        if !alive {
            let _ = docker::call("DELETE", &format!("/containers/{}?force=1", c["Id"].as_str().unwrap_or("")), None);
        }
    }
}

/// Counts what goes through and says so now and then.
struct Counted<'a, R> {
    from: R,
    done: u64,
    total: u64,
    verb: &'a str,
    report: &'a Report,
    told: Option<Instant>,
}

impl<'a, R: Read> Counted<'a, R> {
    fn new(from: R, total: u64, verb: &'a str, report: &'a Report) -> Self {
        Counted { from, done: 0, total, verb, report, told: None }
    }
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.report.cancel.canceled() {
            return Err(io::Error::other("Canceled"));
        }
        let n = self.from.read(buf)?;
        self.done += n as u64;
        if self.told.is_none_or(|t| t.elapsed() > Duration::from_millis(100)) {
            self.told = Some(Instant::now());
            let size = crate::data::fmt_bytes;
            // A tar has a little more in it than the files. And how big those are may not be known.
            let known = self.total > 0;
            let note = if known && self.done < self.total { format!("{} {} of {}", self.verb, size(self.done), size(self.total)) } else { format!("{} {}", self.verb, size(self.done)) };
            self.report.set(Progress { note, fraction: known.then(|| (self.done as f32 / self.total as f32).min(1.)), parts: Vec::new() });
        }
        Ok(n)
    }
}

fn get_tar(id: &str, path: &str, report: &Report) -> Result<Reply, Fault> {
    docker::request("GET", &format!("/containers/{id}/archive?path={}", enc(path)), &[], Body::Nothing, &report.cancel)
}

fn put_tar(id: &str, path: &str, tar: &mut dyn Read, report: &Report) -> Result<(), Fault> {
    docker::request("PUT", &format!("/containers/{id}/archive?path={}", enc(path)), &[], Body::Tar(tar), &report.cancel)?.rest().map(|_| ())
}

fn broken(e: io::Error, report: &Report) -> Fault {
    if report.cancel.canceled() { Fault::Canceled } else { Fault::Broken(e.to_string()) }
}

fn failed(title: String) -> impl Fn(Fault) -> Problem {
    move |f| match f {
        Fault::Canceled => Fault::Canceled.into(),
        f if f.to_string().to_lowercase().contains("no space left") => Problem::new(title.clone(), "The disk is full. Make some room, then try again."),
        f => Problem::new(title.clone(), sentence(&f.to_string())),
    }
}

/// Runs `make` into a file beside `to`, which only takes its name once it's whole. So what has the name is never
/// half a file, and what had it before stays until then.
fn whole_file(to: &Path, make: impl FnOnce(&Path) -> Result<(), Fault>) -> Result<(), Fault> {
    let part = to.with_file_name(format!(".{}.{}.part", to.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    let made = make(&part).and_then(|_| std::fs::rename(&part, to).map_err(|e| Fault::Broken(e.to_string())));
    if made.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    made
}

/// Writes a stream into a file, packed if its name says so, and waits until it's on the disk.
fn write_file(mut from: impl Read, to: &Path, named: &Path, report: &Report) -> Result<(), Fault> {
    let e = |e: io::Error| broken(e, report);
    let mut file = std::fs::File::create(to).map_err(e)?;
    let name = named.to_string_lossy().to_lowercase();
    if name.ends_with(".gz") || name.ends_with(".tgz") {
        let mut gzip = Command::new("/usr/bin/gzip").args(["-c", "-3"]).stdin(Stdio::piped()).stdout(file.try_clone().map_err(e)?).spawn().map_err(e)?;
        let copied = gzip.stdin.take().map(|mut i| io::copy(&mut from, &mut i)).unwrap_or(Ok(0));
        let ended = gzip.wait().map_err(e)?;
        copied.map_err(e)?;
        if !ended.success() {
            return Err(Fault::Broken("gzip couldn't write it".into()));
        }
    } else {
        io::copy(&mut from, &mut file).map_err(e)?;
    }
    file.flush().and_then(|_| file.sync_all()).map_err(e)
}

/// A volume as a tar. `size` is about how much there is, if that's known.
pub fn export_volume(name: &str, to: &Path, size: u64, report: &Report) -> Outcome {
    let saved = Helper::new(&[(name, FROM)]).and_then(|h| {
        let tar = get_tar(&h.0, &format!("{FROM}/."), report)?;
        whole_file(to, |part| write_file(Counted::new(tar, size, "Saved", report), part, to, report))
    });
    saved.map_err(failed(format!("Couldn't export {name}")))?;
    Ok(format!("Exported {name} to {}", to.file_name().unwrap_or_default().to_string_lossy()).into())
}

fn create_volume_now(name: &str) -> Result<(), Fault> {
    docker::call("POST", "/volumes/create", Some(&json!({"Name": name}))).map(|_| ())
}

/// Whether a name is taken, from Docker's answer when asked for the volume. Only "not found" means it's free: what
/// is made under a free name is deleted again when filling it fails, so any other error must stop here.
fn taken(answer: Result<Value, Fault>) -> Result<bool, Fault> {
    match answer {
        Ok(_) => Ok(true),
        Err(Fault::Refused { status: 404, .. }) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Makes a volume and fills it. If that fails, it's gone again, because nobody could tell it isn't complete.
fn filled_volume(name: &str, title: String, fill: impl FnOnce() -> Result<(), Fault>) -> Result<(), Problem> {
    let couldnt = failed(title.clone());
    // Docker says yes to a name that's taken, and would hand out the volume that has it.
    if taken(docker::call("GET", &format!("/volumes/{}", enc(name)), None)).map_err(&couldnt)? {
        return Err(Problem::new(title, format!("There's already a volume called {name}.")));
    }
    create_volume_now(name).map_err(&couldnt)?;
    fill().map_err(|f| {
        // The one that was made just now. The helper that filled it may take a moment to let go of it.
        let gone = (0..GOING).any(|n| {
            std::thread::sleep(Duration::from_millis(100 * n));
            matches!(docker::call("DELETE", &format!("/volumes/{}", enc(name)), None), Ok(_) | Err(Fault::Refused { status: 404, .. }))
        });
        let p = couldnt(f);
        if gone { p } else { Problem { hint: format!("{} The volume {name} is there, but not complete. Delete it.", p.hint), ..p } }
    })
}

pub fn create_volume(name: &str) -> Result<(), Problem> {
    filled_volume(name, format!("Couldn't create {name}"), || Ok(()))
}

/// A new volume from a tar, packed or not.
pub fn import_volume(name: &str, from: &Path, report: &Report) -> Outcome {
    let file = std::fs::File::open(from).map_err(|e| Problem::new(format!("Couldn't open {}", from.display()), sentence(&e.to_string())))?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    filled_volume(name, format!("Couldn't import {}", from.file_name().unwrap_or_default().to_string_lossy()), || {
        let h = Helper::new(&[(name, TO)])?;
        put_tar(&h.0, TO, &mut Counted::new(file, size, "Read", report), report)?;
        dress(&h, top_folder_of(from), report)
    })
    .map_err(|p| if p.hint.to_lowercase().contains("tar") || p.hint.contains("unexpected EOF") { Problem::new(p.title, "It isn't a tar, or it's damaged.") } else { p })?;
    Ok(Done { words: format!("Imported {name}"), made: Some(About::Volume(name.into())) })
}

/// The same from a file, which may be packed. The Mac's tar knows every way of packing.
fn top_folder_of(file: &Path) -> Option<Rights> {
    let mut from = std::ffi::OsString::from("@");
    from.push(file);
    let mut child = Command::new("/usr/bin/tar").args(["-c", "--format", "ustar", "-f", "-"]).arg(from).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let found = child.stdout.take().and_then(top_folder);
    let _ = child.kill();
    let _ = child.wait();
    found
}

pub fn clone_volume(from: &str, to: &str, size: u64, report: &Report) -> Outcome {
    filled_volume(to, format!("Couldn't clone {from}"), || {
        let h = Helper::new(&[(from, FROM), (to, TO)])?;
        let all = || get_tar(&h.0, &format!("{FROM}/."), report);
        let rights = top_folder(all()?);
        put_tar(&h.0, TO, &mut Counted::new(all()?, size, "Copied", report), report)?;
        dress(&h, rights, report)
    })?;
    Ok(Done { words: format!("Cloned {from} to {to}"), made: Some(About::Volume(to.into())) })
}

/// Runs `act` with the container that reaches a place, and the path that place's files are under.
fn reach<T>(place: &Place, write: bool, act: impl FnOnce(&str, &str) -> Result<T, Fault>) -> Result<T, Fault> {
    match place {
        Place::Container(id) => act(id, ""),
        Place::Volume(v) => {
            let at = if write { TO } else { FROM };
            let h = Helper::new(&[(v, at)])?;
            act(&h.0, at)
        }
    }
}

/// Whose something is, and what may be done with it, as its entry in a tar says.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rights {
    uid: u64,
    gid: u64,
    mode: u64,
}

/// The first entry of a tar, if it's the folder that everything else is in.
fn top_folder(mut tar: impl Read) -> Option<Rights> {
    let mut head = [0u8; 512];
    let (mut uid, mut gid) = (None, None);
    loop {
        tar.read_exact(&mut head).ok()?;
        // Long names and big numbers come as an entry of their own, before the one they're about.
        if !matches!(head[156], b'x' | b'g' | b'L' | b'K') {
            break;
        }
        let length = usize::try_from(number(&head[124..136])?).ok().filter(|n| *n < 1 << 20)?;
        let mut extra = vec![0u8; length.div_ceil(512) * 512];
        tar.read_exact(&mut extra).ok()?;
        // Lines like "17 uid=999999999".
        for line in String::from_utf8_lossy(&extra[..length]).lines().filter(|_| head[156] == b'x') {
            match line.split_once(' ').and_then(|(_, l)| l.split_once('=')) {
                Some(("uid", n)) => uid = n.parse().ok(),
                Some(("gid", n)) => gid = n.parse().ok(),
                _ => {}
            }
        }
    }
    let name = head[..100].split(|b| *b == 0).next().unwrap_or(b"");
    let top = head[156] == b'5' && matches!(name, b"." | b"./");
    let (uid, gid) = (uid.or_else(|| number(&head[108..116])), gid.or_else(|| number(&head[116..124])));
    top.then_some(Rights { uid: uid?, gid: gid?, mode: number(&head[100..108])? & 0o7777 })
}

/// A number in a tar: digits of eight, or binary when that's too short, marked by the first bit.
fn number(field: &[u8]) -> Option<u64> {
    if field[0] & 0x80 != 0 {
        return Some(field[1..].iter().fold(0u64, |n, b| n << 8 | *b as u64));
    }
    u64::from_str_radix(std::str::from_utf8(field).ok()?.trim_matches(['\0', ' ']), 8).ok()
}

/// A tar with nothing but a folder, which gives the one that's there these rights.
fn folder_tar(name: &str, r: Rights) -> Vec<u8> {
    let mut head = vec![0u8; 512];
    let mut put = |at: usize, bytes: &[u8]| head[at..at + bytes.len()].copy_from_slice(bytes);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let id = |n: u64| if n < 1 << 21 { format!("{n:07o}\0").into_bytes() } else { (n | 1 << 63).to_be_bytes().to_vec() };
    put(0, format!("{name}/").as_bytes());
    put(100, format!("{:07o}", r.mode).as_bytes());
    put(108, &id(r.uid));
    put(116, &id(r.gid));
    put(124, b"00000000000");
    put(136, format!("{now:011o}").as_bytes());
    // The sum counts itself as spaces. What follows it says that this is a folder.
    put(148, b"        5");
    put(257, b"ustar\x0000");
    let sum: u64 = head.iter().map(|b| *b as u64).sum();
    head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    // The end of a tar is two empty blocks.
    head.resize(512 * 3, 0);
    head
}

/// Gives a volume's own top folder its owner. Docker unpacks everything that's in a folder, but leaves the folder
/// itself as it is, and a database doesn't start on one that isn't its own.
fn dress(helper: &Helper, rights: Option<Rights>, report: &Report) -> Result<(), Fault> {
    match rights {
        Some(r) => put_tar(&helper.0, "/", &mut folder_tar(&TO[1..], r).as_slice(), report),
        None => Ok(()),
    }
}

/// The Mac's own tar, on its way to Docker or from it.
fn mac_tar(args: &[&str], folder: &Path) -> Command {
    let mut c = Command::new("/usr/bin/tar");
    c.args(args).arg("-C").arg(folder);
    // Otherwise it adds a "._" file for everything the Mac notes about a file.
    c.env("COPYFILE_DISABLE", "1");
    c
}

fn ended_well(mut child: Child) -> Result<(), Fault> {
    let mut said = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut said);
    }
    match child.wait() {
        Ok(s) if s.success() => Ok(()),
        _ => Err(Fault::Broken(said.lines().last().unwrap_or("tar stopped").trim_start_matches("tar: ").to_string())),
    }
}

/// Copies files and folders of the Mac into a folder of a container or volume. They get the owner that folder
/// has, so the program that uses them can also change them.
pub fn copy_in(place: &Place, folder: &str, files: &[PathBuf], report: &Report) -> Outcome {
    let words = match files {
        [one] => one.file_name().unwrap_or_default().to_string_lossy().to_string(),
        many => format!("{} files", many.len()),
    };
    reach(place, true, |id, root| {
        let to = format!("{root}{folder}");
        let whose = get_tar(id, &format!("{}/.", to.trim_end_matches('/')), report).ok().and_then(top_folder);
        let (uid, gid) = whose.map_or(("0".into(), "0".into()), |r| (r.uid.to_string(), r.gid.to_string()));
        for f in files {
            let (Some(parent), Some(name)) = (f.parent(), f.file_name()) else { continue };
            let mut child = mac_tar(&["-c", "-f", "-", "--no-xattrs", "--no-mac-metadata", "--uid", &uid, "--gid", &gid, "--uname", "", "--gname", ""], parent)
                .arg("--")
                .arg(name)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| Fault::Broken(e.to_string()))?;
            let out = child.stdout.take().ok_or(Fault::Broken("tar gave nothing".into()))?;
            let sent = put_tar(id, &to, &mut Counted::new(out, 0, "Copied", report), report);
            if sent.is_err() {
                let _ = child.kill();
            }
            // What tar complains about says more than that its output ended.
            ended_well(child).and(sent.clone()).or_else(|e| if sent.is_err() { sent } else { Err(e) })?;
        }
        Ok(())
    })
    .map_err(failed(format!("Couldn't copy {words} in")))?;
    Ok(format!("Copied {words} in").into())
}

/// Copies a file or folder out into a folder of the Mac, under a name that's free there.
pub fn copy_out(place: &Place, path: &str, into: &Path, report: &Report) -> Result<PathBuf, Problem> {
    let name = path.rsplit('/').find(|p| !p.is_empty()).unwrap_or("files").to_string();
    let title = format!("Couldn't save {name}");
    let e = |e: io::Error| failed(title.clone())(Fault::Broken(e.to_string()));
    std::fs::create_dir_all(into).map_err(e)?;
    // Unpacked into a folder of its own first, so nothing that's there already can be replaced.
    let aside = into.join(format!(".firdock-{}-{}", std::process::id(), NTH.fetch_add(1, Relaxed)));
    std::fs::create_dir(&aside).map_err(e)?;
    let done = reach(place, false, |id, root| {
        let mut tar = Counted::new(get_tar(id, &format!("{root}{path}"), report)?, 0, "Saved", report);
        let mut child = mac_tar(&["-x", "-f", "-"], &aside).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| Fault::Broken(e.to_string()))?;
        let copied = child.stdin.take().map(|mut i| io::copy(&mut tar, &mut i)).unwrap_or(Ok(0));
        let ended = ended_well(child);
        copied.map_err(|e| broken(e, report))?;
        ended
    });
    let moved = done.map_err(failed(title.clone())).and_then(|_| {
        let inside = std::fs::read_dir(&aside).map_err(e)?.flatten().next().ok_or_else(|| Problem::new(title.clone(), "It isn't there any more."))?;
        let to = free_path(into, &name);
        std::fs::rename(inside.path(), &to).map_err(e)?;
        Ok(to)
    });
    let _ = std::fs::remove_dir_all(&aside);
    moved
}

/// `name` in `folder`, or `name 2`, `name 3`… when that's taken, as the Finder does.
fn free_path(folder: &Path, name: &str) -> PathBuf {
    let (stem, end) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (1..).map(|n| folder.join(if n == 1 { name.to_string() } else { format!("{stem} {n}{end}") })).find(|p| p.symlink_metadata().is_err()).unwrap_or_default()
}

/// Images with all these names as one tar, that `docker load` or this app can read.
pub fn export_images(names: &[String], to: &Path, size: u64, report: &Report) -> Outcome {
    let words = if names.len() == 1 { names[0].clone() } else { format!("{} images", names.len()) };
    let query = names.iter().map(|n| format!("names={}", enc(n))).collect::<Vec<_>>().join("&");
    let saved = docker::request("GET", &format!("/images/get?{query}"), &[], Body::Nothing, &report.cancel).and_then(|tar| whole_file(to, |part| write_file(Counted::new(tar, size, "Saved", report), part, to, report)));
    saved.map_err(failed(format!("Couldn't export {words}")))?;
    Ok(format!("Exported {words} to {}", to.file_name().unwrap_or_default().to_string_lossy()).into())
}

/// Loads the images in a tar.
pub fn import_images(from: &Path, report: &Report) -> Outcome {
    let title = format!("Couldn't import {}", from.file_name().unwrap_or_default().to_string_lossy());
    let file = std::fs::File::open(from).map_err(|e| Problem::new(title.clone(), sentence(&e.to_string())))?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut loaded = Vec::new();
    let sent = docker::request("POST", "/images/load?quiet=1", &[], Body::Tar(&mut Counted::new(file, size, "Read", report)), &report.cancel).and_then(|r| {
        report.note("Unpacking");
        r.each_line(|v| loaded.extend(loaded_name(v["stream"].as_str().unwrap_or(""))))
    });
    sent.map_err(|f| {
        let m = f.to_string().to_lowercase();
        let other = ["invalid tar header", "manifest.json", "unrecognized image format", "invalid archive", "not found in archive", "unexpected eof", "index.json"].iter().any(|w| m.contains(w));
        if other { Problem::new(title.clone(), "It isn't an image that Docker exported, or it's damaged.") } else { failed(title.clone())(f) }
    })?;
    Ok(match &loaded[..] {
        [] => return Err(Problem::new(title, "There's no image in it.")),
        [one] => Done { words: format!("Imported {one}"), made: Some(About::Image(one.clone())) },
        many => Done { words: format!("Imported {} images", many.len()), made: Some(About::Image(many[0].clone())) },
    })
}

fn loaded_name(line: &str) -> Option<String> {
    let line = line.trim();
    line.strip_prefix("Loaded image: ").or(line.strip_prefix("Loaded image ID: ")).map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name that's wrongly called free would cost someone's volume: Docker hands it out, filling it fails, and
    /// it's deleted as if it had just been made.
    #[test]
    fn a_name_is_only_free_when_docker_says_not_found() {
        let refused = |status| Err(Fault::Refused { status, message: String::new() });
        assert_eq!(taken(Ok(json!({"Name": "data"}))).ok(), Some(true));
        assert_eq!(taken(refused(404)).ok(), Some(false));
        for unknown in [refused(500), refused(400), Err(Fault::Off), Err(Fault::Canceled), Err(Fault::Broken("cut off".into()))] {
            assert!(taken(unknown).is_err());
        }
    }

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("firdock-transfer-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn saved_files_never_replace_others() {
        let d = folder("free");
        assert_eq!(free_path(&d, "a.txt"), d.join("a.txt"));
        std::fs::write(d.join("a.txt"), "").unwrap();
        std::fs::write(d.join("a 2.txt"), "").unwrap();
        std::fs::write(d.join(".env"), "").unwrap();
        assert_eq!((free_path(&d, "a.txt"), free_path(&d, ".env"), free_path(&d, "dir")), (d.join("a 3.txt"), d.join(".env 2"), d.join("dir")));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_failed_export_leaves_what_was_there() {
        let d = folder("whole");
        let to = d.join("x.tar");
        std::fs::write(&to, "old").unwrap();
        let r = whole_file(&to, |part| {
            std::fs::write(part, "half").unwrap();
            Err(Fault::Broken("cut".into()))
        });
        assert!(r.is_err() && std::fs::read_to_string(&to).unwrap() == "old");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "nothing half made stays");
        whole_file(&to, |part| std::fs::write(part, "new").map_err(|e| Fault::Broken(e.to_string()))).unwrap();
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "new");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_top_folders_owner_is_read_and_written() {
        let d = folder("owner");
        std::fs::write(d.join("f"), "x").unwrap();
        let tar = |args: &[&str], what: &str| mac_tar(&[&["-c", "-f", "-"], args].concat(), &d).arg(what).output().unwrap().stdout;
        let read = |uid: &str, gid: &str, format: &str| top_folder(tar(&["--uid", uid, "--gid", gid, "--format", format], ".").as_slice()).map(|r| (r.uid, r.gid));
        assert_eq!(read("999", "70", "ustar"), Some((999, 70)));
        // Too big for the usual place, so it's in an entry of its own before it.
        assert_eq!(read("999999999", "4000000", "pax"), Some((999_999_999, 4_000_000)));
        assert_eq!(top_folder(tar(&[], "f").as_slice()), None, "a tar of one file has no top folder");
        assert_eq!(top_folder([b'x'; 100].as_slice()), None);
        // Packed, as people keep them.
        let packed = d.join("p.tgz");
        std::fs::write(&packed, tar(&["-z", "--uid", "70", "--gid", "71"], "./")).unwrap();
        assert_eq!(top_folder_of(&packed).map(|r| (r.uid, r.gid)), Some((70, 71)));
        for r in [Rights { uid: 70, gid: 71, mode: 0o700 }, Rights { uid: 4_000_000_000, gid: 0, mode: 0o1777 }] {
            let made = folder_tar(".", r);
            assert_eq!(top_folder(made.as_slice()), Some(r));
            let file = d.join("made.tar");
            std::fs::write(&file, made).unwrap();
            let listed = Command::new("/usr/bin/tar").args(["-t", "-v", "-n", "-f"]).arg(&file).output().unwrap();
            let said = String::from_utf8_lossy(&listed.stdout).to_string();
            assert!(listed.status.success() && said.starts_with('d') && said.contains(&r.uid.to_string()), "the Mac's tar reads it too: {said}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn docker_says_what_it_loaded() {
        assert_eq!(loaded_name("Loaded image: nginx:alpine\n").as_deref(), Some("nginx:alpine"));
        assert_eq!(loaded_name("Loaded image ID: sha256:ab"), Some("sha256:ab".into()));
        assert_eq!(loaded_name("Loading layer"), None);
    }
}
