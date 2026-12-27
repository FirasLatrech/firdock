//! What takes the space, how much of it would come back, and deleting exactly what was picked: one thing after
//! the other by name, never with Docker's own "prune", which decides for itself what goes.
use crate::docker::{self, enc, Fault};
use crate::work::{sentence, Outcome, Part, Problem, Progress, Report, Stage};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// How long the Mac gets to take freed blocks back, and how long nothing has to change until it's done.
const SETTLE: Duration = Duration::from_secs(12);
const QUIET: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Container,
    Image,
    Cache,
    Volume,
}

pub const KINDS: [Kind; 4] = [Kind::Container, Kind::Image, Kind::Cache, Kind::Volume];

/// One thing that can go.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub kind: Kind,
    /// What Docker knows it by.
    pub id: String,
    pub name: String,
    pub detail: String,
    /// What deleting just this frees.
    pub size: u64,
    /// The names an image goes by. Deleting the last one deletes the image.
    pub tags: Vec<String>,
}

/// What a layer that several images share takes, and which they are.
#[derive(Clone, Debug, Default)]
struct Layer {
    size: u64,
    images: HashSet<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Usage {
    /// Only what nothing uses.
    pub items: Vec<Item>,
    /// Everything there is of each kind, in the order of `KINDS`: bytes and how many.
    pub totals: [(u64, usize); 4],
    layers: Vec<Layer>,
    /// Images that nothing uses once these containers are gone.
    held: HashMap<String, HashSet<String>>,
    pub disk: u64,
}

fn list<'a>(v: &'a Value, key: &str, usage: &str) -> impl Iterator<Item = &'a Value> {
    // Docker 29 has both, and may drop the old one some day.
    v[key].as_array().or(v[usage]["Items"].as_array()).into_iter().flatten()
}

fn bytes(v: &Value) -> u64 {
    v.as_i64().unwrap_or(0).max(0) as u64
}

impl Usage {
    /// Reads Docker's own account. `layers` gives the size of each layer of an image, the bottom one first,
    /// with a name that says which layers are below it.
    fn read(df: &Value, layers: impl Fn(&str) -> Vec<(String, u64)>) -> Usage {
        let mut u = Usage::default();
        let mut used: HashMap<String, HashSet<String>> = HashMap::new();
        let mut mounted: HashSet<&str> = HashSet::new();
        let mut stopped = HashSet::new();
        for c in list(df, "Containers", "ContainerUsage") {
            let id = c["Id"].as_str().unwrap_or("").to_string();
            used.entry(c["ImageID"].as_str().unwrap_or("").into()).or_default().insert(id.clone());
            mounted.extend(c["Mounts"].as_array().into_iter().flatten().filter_map(|m| m["Name"].as_str()));
            let size = bytes(&c["SizeRw"]);
            u.add(Kind::Container, size);
            if matches!(c["State"].as_str(), Some("exited" | "created" | "dead")) {
                stopped.insert(id.clone());
                let name = c["Names"][0].as_str().unwrap_or("").trim_start_matches('/').to_string();
                u.items.push(Item { kind: Kind::Container, id, name, detail: format!("{} · {}", c["Image"].as_str().unwrap_or(""), c["Status"].as_str().unwrap_or("")), size, tags: Vec::new() });
            }
        }
        let mut all: HashMap<String, Layer> = HashMap::new();
        // For each image that shares any: what those layers take together, and which they are.
        let mut sharing: Vec<(u64, Vec<(String, u64)>)> = Vec::new();
        for i in list(df, "Images", "ImageUsage") {
            let id = i["Id"].as_str().unwrap_or("").to_string();
            let (size, shared) = (bytes(&i["Size"]), bytes(&i["SharedSize"]).min(bytes(&i["Size"])));
            u.add(Kind::Image, size - shared);
            let mut tags: Vec<String> = i["RepoTags"].as_array().into_iter().flatten().filter_map(|t| t.as_str()).filter(|t| !t.contains("<none>")).map(String::from).collect();
            tags.sort();
            if shared > 0 {
                let of_image = layers(&id);
                for (chain, _) in &of_image {
                    all.entry(chain.clone()).or_default().images.insert(id.clone());
                }
                sharing.push((shared, of_image));
            }
            let users = used.remove(&id).unwrap_or_default();
            if users.is_subset(&stopped) {
                let name = tags.first().cloned().unwrap_or_else(|| id.trim_start_matches("sha256:").chars().take(12).collect());
                let detail = if tags.is_empty() { "Untagged".to_string() } else { tags.iter().skip(1).cloned().collect::<Vec<_>>().join(", ") };
                u.items.push(Item { kind: Kind::Image, id: id.clone(), name, detail, size: size - shared, tags });
                u.held.insert(id, users);
            }
        }
        all.retain(|_, l| l.images.len() > 1);
        measure(&mut all, sharing);
        u.layers = all.into_values().collect();
        u.totals[1].0 += u.layers.iter().map(|l| l.size).sum::<u64>();
        let entries: Vec<&Value> = list(df, "BuildCache", "BuildCacheUsage").collect();
        let kept: u64 = entries.iter().filter(|b| b["InUse"] == true).map(|b| bytes(&b["Size"])).sum();
        // Docker calls a piece of the cache shared when another piece builds on it, and then counts it as if it
        // couldn't go. What's in the store and belongs to no image and no container is the cache.
        let one_store = list(df, "Images", "ImageUsage").any(|i| i["Descriptor"].is_object());
        let cache = match one_store {
            true => bytes(&df["LayersSize"]).saturating_sub(u.totals[1].0 + u.totals[0].0),
            false => entries.iter().filter(|b| b["Shared"] != true).map(|b| bytes(&b["Size"])).sum(),
        };
        if !entries.is_empty() {
            u.totals[2] = (cache, entries.len());
        }
        if !entries.is_empty() && cache > kept {
            u.items.push(Item { kind: Kind::Cache, id: "all".into(), name: "Build cache".into(), detail: String::new(), size: cache - kept, tags: Vec::new() });
        }
        for v in list(df, "Volumes", "VolumeUsage") {
            let name = v["Name"].as_str().unwrap_or("").to_string();
            let size = bytes(&v["UsageData"]["Size"]);
            u.add(Kind::Volume, size);
            if v["UsageData"]["RefCount"].as_i64().unwrap_or(0) <= 0 && !mounted.contains(name.as_str()) {
                let labels = &v["Labels"];
                let detail = match labels["com.docker.compose.project"].as_str() {
                    Some(p) => format!("Made for the project {p}"),
                    None if !labels["com.docker.volume.anonymous"].is_null() => "Without a name, left by a deleted container".into(),
                    None => String::new(),
                };
                u.items.push(Item { kind: Kind::Volume, id: name.clone(), name, detail, size, tags: Vec::new() });
            }
        }
        // The biggest first, so what matters is on top.
        u.items.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
        u
    }

    fn add(&mut self, kind: Kind, size: u64) {
        let t = &mut self.totals[KINDS.iter().position(|k| *k == kind).unwrap_or(0)];
        *t = (t.0 + size, t.1 + 1);
    }

    /// Whether an item can be picked now: an image can't while a container that isn't picked has it.
    pub fn free(&self, item: &Item, picked: &HashSet<(Kind, String)>) -> bool {
        item.kind != Kind::Image || self.held.get(&item.id).is_none_or(|h| h.iter().all(|c| picked.contains(&(Kind::Container, c.clone()))))
    }

    /// What deleting the picked things frees. Layers that several images share only go with the last of them.
    pub fn freed(&self, picked: &HashSet<(Kind, String)>) -> u64 {
        let own: u64 = self.items.iter().filter(|i| picked.contains(&(i.kind, i.id.clone())) && self.free(i, picked)).map(|i| i.size).sum();
        let shared: u64 = self.layers.iter().filter(|l| l.images.iter().all(|i| picked.contains(&(Kind::Image, i.clone())))).map(|l| l.size).sum();
        own + shared
    }

    /// Picked beforehand is only what Docker makes again by itself: the build cache, and images that have
    /// lost their name to a newer one.
    pub fn safe(&self) -> HashSet<(Kind, String)> {
        let none = HashSet::new();
        self.items.iter().filter(|i| i.kind == Kind::Cache || i.kind == Kind::Image && i.tags.is_empty() && self.free(i, &none)).map(|i| (i.kind, i.id.clone())).collect()
    }
}

/// Works out what each shared layer takes. Docker stores a layer packed as well as unpacked, and tells only the
/// unpacked size of each, but it does say what all the shared layers of an image take together. Images that share
/// few come first: what's known from them leaves less to guess for the others.
fn measure(all: &mut HashMap<String, Layer>, mut sharing: Vec<(u64, Vec<(String, u64)>)>) {
    let mut known: HashSet<String> = HashSet::new();
    for (_, layers) in sharing.iter_mut() {
        layers.retain(|(chain, _)| all.contains_key(chain));
    }
    sharing.sort_by_key(|(_, layers)| layers.len());
    for (together, layers) in sharing {
        let there: u64 = layers.iter().filter(|(c, _)| known.contains(c)).map(|(c, _)| all[c].size).sum();
        let new: Vec<&(String, u64)> = layers.iter().filter(|(c, _)| !known.contains(c)).collect();
        let unpacked: u64 = new.iter().map(|(_, s)| s).sum();
        let left = together.saturating_sub(there);
        for (chain, size) in new.iter() {
            let part = if unpacked > 0 { *size as f64 / unpacked as f64 } else { 1. / new.len() as f64 };
            all.get_mut(chain).expect("kept above").size = (left as f64 * part) as u64;
            known.insert(chain.clone());
        }
    }
}

/// Asks Docker what there is. Measuring volumes and containers takes a moment.
pub fn usage() -> Result<Usage, Fault> {
    let df = docker::call("GET", "/system/df", None)?;
    let ids: Vec<String> = list(&df, "Images", "ImageUsage").filter(|i| bytes(&i["SharedSize"]) > 0).filter_map(|i| i["Id"].as_str().map(String::from)).collect();
    // A few at a time: an answer takes Docker some milliseconds of reading.
    let layers: HashMap<String, Vec<(String, u64)>> = std::thread::scope(|s| {
        let jobs: Vec<_> = ids.chunks(ids.len().div_ceil(4).max(1)).map(|some| s.spawn(move || some.iter().map(|id| (id.clone(), layers_of(id))).collect::<Vec<_>>())).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).flatten().collect()
    });
    let mut u = Usage::read(&df, |id| layers.get(id).cloned().unwrap_or_default());
    u.disk = disk_image();
    Ok(u)
}

/// The layers of an image, each named after everything up to it, so the same name means the same layer.
fn layers_of(id: &str) -> Vec<(String, u64)> {
    let get = |path: &str| docker::call("GET", path, None).unwrap_or_default();
    let image = get(&format!("/images/{id}/json"));
    let history = get(&format!("/images/{id}/history"));
    chain(&image["RootFS"]["Layers"], &history)
}

fn chain(diffs: &Value, history: &Value) -> Vec<(String, u64)> {
    let diffs: Vec<&str> = diffs.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    // Steps that change no file aren't layers. The history starts with the last step.
    let sizes: Vec<u64> = history.as_array().into_iter().flatten().rev().map(|h| bytes(&h["Size"])).filter(|s| *s > 0).collect();
    let mut below = String::new();
    diffs
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let d = d.trim_start_matches("sha256:");
            below = format!("{below}/{}", d.get(..16).unwrap_or(d));
            (below.clone(), sizes.get(i).copied().unwrap_or(0))
        })
        .collect()
}

/// What the VM's disk really takes on this Mac. The file is sparse: it only has the blocks that were written.
pub fn disk_image() -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(crate::channel::home() + "/data.img").map(|m| m.blocks() * 512).unwrap_or(0)
}

/// Waits until the Mac has taken back what was freed: the disk gives blocks up a moment after files are gone.
fn settle(cancel: &crate::docker::Cancel) -> u64 {
    let (start, mut last, mut since) = (Instant::now(), disk_image(), Instant::now());
    while start.elapsed() < SETTLE && since.elapsed() < QUIET && !cancel.canceled() {
        std::thread::sleep(Duration::from_millis(200));
        let now = disk_image();
        // Something is always written a little.
        if now.abs_diff(last) > 1_000_000 {
            (last, since) = (now, Instant::now());
        }
    }
    disk_image()
}

/// Deletes the picked things and nothing else, and says what the Mac got back.
pub fn clean(items: &[Item], report: &Report) -> Outcome {
    let before = disk_image();
    let mut parts: Vec<Part> = items.iter().map(|i| Part { name: i.name.clone(), text: String::new(), stage: Stage::Waiting, done: 0, total: i.size }).collect();
    let tell = |parts: &[Part], note: String, n: usize| report.set(Progress { note, fraction: Some(n as f32 / (parts.len() + 1) as f32), parts: parts.to_vec() });
    // Containers before the images and volumes they hold on to.
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|i| KINDS.iter().position(|k| *k == items[*i].kind));
    for (n, i) in order.into_iter().enumerate() {
        if report.cancel.canceled() {
            return Err(Fault::Canceled.into());
        }
        parts[i].stage = Stage::Working;
        tell(&parts, format!("Deleting {}", items[i].name), n);
        match delete(&items[i], report) {
            Ok(()) => (parts[i].stage, parts[i].text) = (Stage::Done, "Deleted".into()),
            Err(Fault::Canceled) => return Err(Fault::Canceled.into()),
            Err(Fault::Off) => return Err(Fault::Off.into()),
            Err(f) => (parts[i].stage, parts[i].text) = (Stage::Failed, why_kept(&f)),
        }
        tell(&parts, format!("Deleting {}", items[i].name), n + 1);
    }
    let count = parts.len();
    tell(&parts, "Giving the space back to the Mac".into(), count);
    let back = before.saturating_sub(settle(&report.cancel));
    let kept = parts.iter().filter(|p| p.stage == Stage::Failed).count();
    tell(&parts, String::new(), count + 1);
    if kept == count {
        return Err(Problem::new("Nothing was deleted", parts.iter().map(|p| format!("{}: {}", p.name, p.text)).collect::<Vec<_>>().join(" ")));
    }
    Ok(match back {
        0..=999_999 => "Cleaned up. It took next to no space".to_string(),
        _ => format!("Your Mac got {} back", crate::data::fmt_bytes(back)),
    }
    .into())
}

fn delete(item: &Item, report: &Report) -> Result<(), Fault> {
    let go = |method: &str, path: &str| docker::request(method, path, &[], docker::Body::Nothing, &report.cancel).and_then(|r| r.rest()).map(|_| ());
    match item.kind {
        Kind::Container => go("DELETE", &format!("/containers/{}", item.id)),
        Kind::Volume => go("DELETE", &format!("/volumes/{}", enc(&item.id))),
        Kind::Cache => go("POST", "/build/prune?all=1"),
        Kind::Image => delete_image(&item.id, &item.tags),
    }
}

/// Takes one name off an image, and deletes the image if that was the last. Never forced, so Docker refuses if
/// something needs it, and without the untagged images it was built on, which nobody was asked about.
fn delete_name(name: &str) -> Result<(), Fault> {
    docker::call("DELETE", &format!("/images/{}?noprune=1", enc(name)), None).map(|_| ())
}

/// The image a name leads to now, and all names it goes by.
fn look_up(name: &str) -> Result<(String, Vec<String>), Fault> {
    let i = docker::call("GET", &format!("/images/{}/json", enc(name)), None)?;
    let tags = i["RepoTags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(String::from)).collect();
    Ok((i["Id"].as_str().unwrap_or("").to_string(), tags))
}

/// Deletes an image under all these names. A name that leads to another image by now, because that was pulled
/// or built meanwhile, is left alone.
pub fn delete_image(id: &str, tags: &[String]) -> Result<(), Fault> {
    if tags.is_empty() {
        return delete_name(id);
    }
    for t in tags {
        match look_up(t) {
            Err(Fault::Refused { status: 404, .. }) => {}
            Err(e) => return Err(e),
            Ok((now, _)) if now != id => return Err(Fault::Refused { status: 409, message: format!("{t} is another image now, so it was left alone") }),
            Ok(_) => delete_name(t)?,
        }
    }
    Ok(())
}

/// Takes a name off an image, as long as it has others. The last one would take the image along.
pub fn untag(id: &str, tag: &str) -> Result<(), Fault> {
    match look_up(tag)? {
        (now, tags) if now == id && tags.len() > 1 => delete_name(tag),
        _ => Err(Fault::Refused { status: 409, message: "It's the image's only name by now. Delete the image instead".into() }),
    }
}

fn why_kept(f: &Fault) -> String {
    let Fault::Refused { message, .. } = f else { return sentence(&f.to_string()) };
    let m = message.to_lowercase();
    if m.contains("another image now") {
        "It leads to another image now.".into()
    } else if m.contains("container is running") || m.contains("is running: stop") {
        "It runs again.".into()
    } else if m.contains("in use") || m.contains("is using") || m.contains("being used") {
        "Something uses it now.".into()
    } else if m.contains("no such") {
        "It was gone already.".into()
    } else {
        sentence(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn df() -> Value {
        json!({
            // The images' 1000, the containers' 12 and the cache's 40.
            "LayersSize": 1052,
            "Containers": [
                {"Id": "c1", "Names": ["/web"], "Image": "web:1", "ImageID": "web", "State": "running", "SizeRw": 5, "Mounts": [{"Type": "volume", "Name": "data"}]},
                {"Id": "c2", "Names": ["/job"], "Image": "job:1", "ImageID": "job", "State": "exited", "Status": "Exited (0) 2 hours ago", "SizeRw": 7, "Mounts": []},
            ],
            // `old` and `job` share a base of 100 with `web`, and 200 more with each other.
            "Images": [
                {"Id": "web", "RepoTags": ["web:1"], "Size": 300, "SharedSize": 100, "Descriptor": {}},
                {"Id": "job", "RepoTags": ["job:1"], "Size": 400, "SharedSize": 300},
                {"Id": "old", "RepoTags": ["old:2", "old:1"], "Size": 350, "SharedSize": 300},
                {"Id": "sha256:lost", "RepoTags": ["<none>:<none>"], "Size": 350, "SharedSize": 0},
            ],
            "BuildCache": [{"Size": 10, "InUse": false, "Shared": false}, {"Size": 30, "InUse": false, "Shared": true}, {"Size": 999, "InUse": false, "Shared": true}],
            "Volumes": [
                {"Name": "data", "UsageData": {"Size": 11, "RefCount": 1}},
                {"Name": "left", "UsageData": {"Size": 13, "RefCount": 0}, "Labels": {"com.docker.volume.anonymous": ""}},
                {"Name": "unmeasured", "UsageData": {"Size": -1, "RefCount": -1}},
            ],
        })
    }

    fn read() -> Usage {
        Usage::read(&df(), |id| {
            let base = ("/base".to_string(), 100);
            match id {
                "web" => vec![base, ("/base/w".into(), 200)],
                "job" => vec![base, ("/base/s".into(), 200), ("/base/s/j".into(), 100)],
                "old" => vec![base, ("/base/s".into(), 200), ("/base/s/o".into(), 50)],
                _ => vec![],
            }
        })
    }

    fn pick(list: &[(Kind, &str)]) -> HashSet<(Kind, String)> {
        list.iter().map(|(k, i)| (*k, i.to_string())).collect()
    }

    #[test]
    fn lists_only_what_nothing_uses() {
        let u = read();
        let of = |k: Kind| u.items.iter().filter(|i| i.kind == k).map(|i| (i.name.as_str(), i.size)).collect::<Vec<_>>();
        assert_eq!(of(Kind::Container), [("job", 7)]);
        assert_eq!(of(Kind::Image), [("lost", 350), ("job:1", 100), ("old:1", 50)]);
        assert_eq!(of(Kind::Cache), [("Build cache", 40)]);
        assert_eq!(of(Kind::Volume), [("left", 13), ("unmeasured", 0)]);
        assert_eq!(u.totals, [(12, 2), (1000, 4), (40, 3), (24, 3)]);
        // Docker's older way to store images keeps the cache apart, and says itself what's an image's too.
        let mut old = df();
        old["Images"][0].as_object_mut().unwrap().remove("Descriptor");
        assert_eq!(Usage::read(&old, |_| Vec::new()).totals[2], (10, 3));
    }

    /// As measured: `docker build` made two images on alpine, one on top of the other.
    #[test]
    fn a_layer_is_measured_by_the_images_that_have_it() {
        let (base, app, own) = (("/b".to_string(), 9_310_208), ("/b/a".to_string(), 41_947_136), ("/b/a/o".to_string(), 15_736_832));
        let mut all: HashMap<String, Layer> = ["/b", "/b/a", "/b/a/o"].map(|c| (c.to_string(), Layer::default())).into();
        let more = ("/b/a/o/m".to_string(), 10_489_856);
        measure(&mut all, vec![(128_874_032, vec![base.clone(), app.clone(), own.clone(), more]), (13_500_429, vec![base.clone()]), (128_874_032, vec![base, app, own])]);
        assert_eq!(all["/b"].size, 13_500_429);
        assert!(all["/b/a"].size.abs_diff(83_898_000) < 10_000, "{}", all["/b/a"].size);
        assert!(all.values().map(|l| l.size).sum::<u64>().abs_diff(128_874_032) < 3);
    }

    #[test]
    fn shared_layers_come_back_with_the_last_image_that_has_them() {
        let u = read();
        assert_eq!(u.freed(&pick(&[(Kind::Image, "old")])), 50);
        let job = u.items.iter().find(|i| i.id == "job").unwrap();
        // The stopped container still holds this one.
        assert!(!u.free(job, &pick(&[(Kind::Image, "job")])));
        assert_eq!(u.freed(&pick(&[(Kind::Image, "job")])), 0);
        let both = pick(&[(Kind::Container, "c2"), (Kind::Image, "job"), (Kind::Image, "old")]);
        assert!(u.free(job, &both));
        // 7 of the container, 100 and 50 of their own, and the 200 they share. The base stays for `web`.
        assert_eq!(u.freed(&both), 357);
    }

    #[test]
    fn nothing_that_cant_be_made_again_is_picked_beforehand() {
        assert_eq!(read().safe(), pick(&[(Kind::Cache, "all"), (Kind::Image, "sha256:lost")]));
    }

    #[test]
    fn layers_are_named_by_all_that_is_below() {
        let history = json!([{"Size": 30}, {"Size": 0}, {"Size": 20}, {"Size": 10}]);
        let l = chain(&json!(["sha256:aaaaaaaaaaaaaaaaaaaa", "sha256:bbbbbbbbbbbbbbbbbbbb", "sha256:cccccccccccccccccccc"]), &history);
        assert_eq!(l.iter().map(|(_, s)| *s).collect::<Vec<_>>(), [10, 20, 30]);
        assert_eq!(l[1].0, "/aaaaaaaaaaaaaaaa/bbbbbbbbbbbbbbbb");
        assert_eq!(chain(&Value::Null, &Value::Null), []);
        assert_eq!(chain(&json!(["sha256:a"]), &json!([{"Size": 0}])), [("/a".to_string(), 0)]);
    }

    #[test]
    fn what_stays_says_why() {
        let r = |m: &str| why_kept(&Fault::Refused { status: 409, message: m.into() });
        assert_eq!(r("cannot remove container \"/x\": container is running: stop the container before removing or force remove"), "It runs again.");
        assert_eq!(r("remove data: volume is in use - [abc]"), "Something uses it now.");
        assert_eq!(r("conflict: unable to delete a (must be forced) - container b is using its referenced image c"), "Something uses it now.");
        assert_eq!(r("No such image: x"), "It was gone already.");
    }
}
