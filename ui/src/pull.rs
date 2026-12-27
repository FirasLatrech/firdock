//! Pulling an image: the name as people type it, Docker's progress line by line, and its errors in plain words.
use crate::docker::{self, enc, Body, Fault};
use crate::work::{Outcome, Part, Problem, Progress, Remedy, Report, Stage};
use serde_json::Value;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const HUB: &str = "docker.io";
/// How far back the speed looks. Docker reports in steps of a megabyte, so a shorter look jumps around.
const LOOK_BACK: Duration = Duration::from_secs(4);

/// An image's name, taken apart: "ghcr.io/me/app:1.2".
#[derive(Clone, Debug, PartialEq)]
pub struct Reference {
    pub registry: String,
    /// "library/nginx" for Docker's own images.
    pub path: String,
    pub tag: String,
    pub digest: Option<String>,
}

impl Reference {
    /// Reads what was typed or pasted, `docker pull nginx` and a Docker Hub address included.
    pub fn parse(typed: &str) -> Result<Reference, &'static str> {
        let typed = typed.trim();
        let name = match typed.split_whitespace().collect::<Vec<_>>()[..] {
            [] => return Err("Type the name of an image, like nginx or postgres:18."),
            [name] => name,
            ["docker", "pull", ref options @ .., name] if options.iter().all(|o| o.starts_with('-')) => name,
            _ => return Err("A name has no spaces in it."),
        };
        let name = match name.strip_prefix("https://").or(name.strip_prefix("http://")) {
            Some(address) => address.trim_end_matches('/'),
            None => name,
        };
        let hub = name.strip_prefix("hub.docker.com/").map(|p| p.strip_prefix("_/").or(p.strip_prefix("r/")).unwrap_or(p));
        let name = hub.unwrap_or(name);
        let (name, digest) = match name.split_once('@') {
            Some((n, d)) if d.strip_prefix("sha256:").is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())) => (n, Some(d.to_string())),
            Some(_) => return Err("What comes after @ has to be a whole sha256 digest."),
            None => (name, None),
        };
        let (name, tag) = match name.rsplit_once(':') {
            Some((n, t)) if !t.contains('/') => (n, Some(t)),
            _ => (name, None),
        };
        let (registry, path) = match name.split_once('/') {
            Some((r, p)) if r == "localhost" || r.contains(['.', ':']) => (r, p.to_string()),
            _ => (HUB, name.to_string()),
        };
        let registry = if registry == "index.docker.io" { HUB } else { registry };
        let part = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)) && !p.starts_with(['.', '_', '-']) && !p.ends_with(['.', '_', '-']);
        if path.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err("Image names are written in lowercase.");
        }
        if !path.split('/').all(part) {
            return Err("That isn't an image name. They look like nginx, postgres:18 or ghcr.io/owner/app.");
        }
        let tag = tag.unwrap_or("latest");
        if !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) || tag.is_empty() || tag.len() > 128 || tag.starts_with(['.', '-']) {
            return Err("A tag has only letters, digits, dots, dashes and underscores.");
        }
        let path = if registry == HUB && !path.contains('/') { format!("library/{path}") } else { path };
        Ok(Reference { registry: registry.to_string(), path, tag: tag.to_string(), digest })
    }

    /// The name without a tag, as Docker shows it.
    pub fn repo(&self) -> String {
        match self.registry.as_str() {
            HUB => self.path.strip_prefix("library/").unwrap_or(&self.path).to_string(),
            r => format!("{r}/{}", self.path),
        }
    }

    pub fn name(&self) -> String {
        match &self.digest {
            Some(d) => format!("{}@{d}", self.repo()),
            None => format!("{}:{}", self.repo(), self.tag),
        }
    }

    fn registry_name(&self) -> &str {
        if self.registry == HUB { "Docker Hub" } else { &self.registry }
    }

    /// The request that pulls it. Without a tag Docker would fetch every one there is.
    pub fn request(&self, platform: Option<&str>) -> String {
        let which = self.digest.as_ref().unwrap_or(&self.tag);
        format!("/images/create?fromImage={}&tag={}{}", enc(&self.repo()), enc(which), platform.map(|p| format!("&platform={}", enc(p))).unwrap_or_default())
    }

    /// Where to look its tags up.
    pub fn page(&self) -> Option<String> {
        (self.registry == HUB).then(|| match self.path.strip_prefix("library/") {
            Some(p) => format!("https://hub.docker.com/_/{p}/tags"),
            None => format!("https://hub.docker.com/r/{}/tags", self.path),
        })
    }

    pub fn login(&self) -> String {
        if self.registry == HUB { "docker login".into() } else { format!("docker login {}", self.registry) }
    }
}

struct Layer {
    id: String,
    stage: Stage,
    text: &'static str,
    done: u64,
    total: u64,
}

/// What Docker has said about a pull so far.
#[derive(Default)]
pub struct Pull {
    layers: Vec<Layer>,
    samples: VecDeque<(Instant, u64)>,
    /// Only ever grows, although layers whose size turns up late make the whole bigger.
    shown: f32,
    /// The image was here already.
    pub up_to_date: bool,
}

impl Pull {
    pub fn line(&mut self, v: &Value, now: Instant) {
        let status = v["status"].as_str().unwrap_or("");
        if status.starts_with("Status: ") {
            self.up_to_date = status.contains("up to date");
        }
        let (stage, text) = match status {
            "Pulling fs layer" | "Waiting" => (Stage::Waiting, "Waiting"),
            "Downloading" => (Stage::Working, "Downloading"),
            "Verifying Checksum" | "Download complete" => (Stage::Working, "Downloaded"),
            "Extracting" => (Stage::Working, "Unpacking"),
            "Pull complete" => (Stage::Done, "Done"),
            "Already exists" => (Stage::Done, "Already here"),
            _ => return,
        };
        let Some(id) = v["id"].as_str() else { return };
        let layer = match self.layers.iter().position(|l| l.id == id) {
            Some(i) => &mut self.layers[i],
            None => {
                self.layers.push(Layer { id: id.to_string(), stage, text, done: 0, total: 0 });
                self.layers.last_mut().unwrap()
            }
        };
        (layer.stage, layer.text) = (stage, text);
        match status {
            "Downloading" => {
                layer.done = v["progressDetail"]["current"].as_u64().unwrap_or(layer.done);
                layer.total = v["progressDetail"]["total"].as_u64().unwrap_or(layer.total).max(layer.done);
            }
            "Pulling fs layer" | "Waiting" | "Already exists" => {}
            // Small ones are here before Docker has said how big they are.
            _ => layer.done = layer.total,
        }
        let done = self.done();
        if self.samples.back().is_none_or(|(_, d)| *d != done) {
            self.samples.push_back((now, done));
        }
        // One sample from before the look back stays, to measure from.
        while self.samples.get(1).is_some_and(|(t, _)| now.duration_since(*t) > LOOK_BACK) {
            self.samples.pop_front();
        }
    }

    fn done(&self) -> u64 {
        self.layers.iter().map(|l| l.done).sum()
    }

    /// Bytes a second, over the last moments.
    fn speed(&self, now: Instant) -> Option<u64> {
        let (from, start) = self.samples.front()?;
        let past = now.duration_since(*from).as_secs_f64();
        let bytes = self.done() - start;
        (bytes > 0 && past > 0.4).then(|| (bytes as f64 / past) as u64)
    }

    pub fn progress(&mut self, now: Instant) -> Progress {
        let downloading = self.layers.iter().any(|l| matches!(l.text, "Waiting" | "Downloading"));
        let (known, unknown): (Vec<&Layer>, Vec<&Layer>) = self.layers.iter().filter(|l| l.text != "Already here").partition(|l| l.total > 0 || l.text != "Waiting");
        let total: u64 = known.iter().map(|l| l.total).sum();
        let done = self.done();
        // Layers that haven't said how big they are count as average ones.
        let whole = total + unknown.len() as u64 * if known.is_empty() { 0 } else { total / known.len() as u64 };
        if whole > 0 {
            let unpacked = known.iter().filter(|l| l.stage == Stage::Done).map(|l| l.total).sum::<u64>();
            // Unpacking comes after, and takes a while too.
            self.shown = self.shown.max((0.9 * done as f32 + 0.1 * unpacked as f32) / whole as f32).min(1.);
        }
        let size = crate::data::fmt_bytes;
        let note = if self.layers.is_empty() {
            "Asking the registry".to_string()
        } else if !downloading {
            "Unpacking".to_string()
        } else {
            let of = if unknown.is_empty() { format!("{} of {}", size(done), size(total)) } else { format!("{} so far", size(done)) };
            let speed = self.speed(now);
            let left = speed.filter(|_| unknown.is_empty()).map(|s| (total - done) / s.max(1)).map(|s| format!("{} left", crate::work::duration(s)));
            [Some(of), speed.map(|s| format!("{}/s", size(s))), left].into_iter().flatten().collect::<Vec<_>>().join(" · ")
        };
        let parts = self.layers.iter().map(|l| Part { name: l.id.clone(), text: l.text.into(), stage: l.stage, done: l.done, total: l.total }).collect();
        Progress { note, fraction: (whole > 0).then_some(self.shown), parts }
    }
}

/// Pulls, telling `report` how far it is.
pub fn run(image: &Reference, platform: Option<&str>, report: &Report) -> Outcome {
    let mut pull = Pull::default();
    let mut ask = |login: &[(&str, &str)]| {
        docker::request("POST", &image.request(platform), login, Body::Nothing, &report.cancel).and_then(|r| {
            r.each_line(|v| {
                let now = Instant::now();
                pull.line(v, now);
                report.set(pull.progress(now));
            })
        })
    };
    let mut told = ask(&[]);
    if told.as_ref().is_err_and(wants_login) {
        if let Some(login) = crate::login::find(&image.registry) {
            told = ask(&[("X-Registry-Auth", &login)]);
        }
    }
    match told {
        Ok(()) if pull.up_to_date => Ok(format!("{} is up to date", image.name()).into()),
        Ok(()) => Ok(format!("Pulled {}", image.name()).into()),
        Err(f) => Err(explain(&f, image, platform)),
    }
}

/// Whether a registry may give out with a login what it just refused.
fn wants_login(f: &Fault) -> bool {
    let Fault::Refused { message, .. } = f else { return false };
    let m = message.to_lowercase();
    ["denied", "unauthorized", "401", "403", "forbidden", "authentication required", "no basic auth", "toomanyrequests", "rate limit"].iter().any(|w| m.contains(w))
}

/// A failed pull, in words that say what to do.
pub fn explain(fault: &Fault, image: &Reference, platform: Option<&str>) -> Problem {
    let Fault::Refused { message, .. } = fault else { return Problem::new("The pull stopped", fault.to_string()) };
    let m = message.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| m.contains(w));
    let (repo, registry) = (image.repo(), image.registry_name());
    let hub = image.registry == HUB;
    if has(&["toomanyrequests", "rate limit", "429"]) {
        return Problem::new(format!("{registry} doesn't let you pull more right now"), "It limits how much can be pulled without an account. Wait a while, or log in and try again.").remedy(Remedy::Copy(image.login()));
    }
    if has(&["no space left on device"]) {
        return Problem::new("The disk is full", "There's no room left for this image. Clean up, then try again.").remedy(Remedy::CleanUp);
    }
    if has(&["no matching manifest", "no match for platform", "does not provide the specified platform"]) {
        return match platform {
            Some("linux/amd64") => Problem::new(format!("{} has no Intel version", image.name()), "Try it without choosing a processor."),
            _ => Problem::new(format!("{} has no version for Apple Silicon", image.name()), "Pull the Intel version instead. It runs through Rosetta.").remedy(Remedy::Intel),
        };
    }
    if has(&["incorrect username or password", "authentication required: ", "token has expired"]) {
        return Problem::new(format!("{registry} doesn't accept your login"), "Log in again, then try once more.").remedy(Remedy::Copy(image.login()));
    }
    // The registry won't say whether it's missing or private, so neither can we.
    if has(&["pull access denied", "repository does not exist"]) && hub {
        return Problem::new(format!("There's no {repo} on Docker Hub, or it's private"), "Check the name. If it's private, log in first.").remedy(Remedy::Copy(image.login()));
    }
    if has(&["denied", "unauthorized", "401", "403", "forbidden", "authentication required", "no basic auth"]) {
        return Problem::new(format!("{registry} wants a login for {repo}"), "It's private, or the name is wrong. Log in, then try again.").remedy(Remedy::Copy(image.login()));
    }
    if has(&["not found", "manifest unknown", "name unknown"]) && !has(&["no such host", "lookup "]) {
        let p = match &image.digest {
            Some(_) => Problem::new(format!("{repo} has no image with this digest"), "It may have been deleted."),
            None => Problem::new(format!("{repo} has no tag “{}”", image.tag), "Check which tags there are."),
        };
        return match image.page() {
            Some(page) => p.remedy(Remedy::Open(page)),
            None => p,
        };
    }
    if has(&["server gave http response to https client"]) {
        return Problem::new(format!("{registry} doesn't use HTTPS"), "Docker refuses that unless you allow it: add it to insecure-registries in daemon.json, and restart Firdock.");
    }
    if has(&["x509", "certificate"]) {
        return Problem::new(format!("{registry}'s certificate isn't trusted"), "It's signed by someone Docker doesn't know. A company's registry often is.");
    }
    if has(&["connection refused"]) {
        return Problem::new(format!("Nothing answers at {registry}"), "Check that the registry runs, and that the port is right.");
    }
    if has(&["no such host", "server misbehaving", "dial tcp", "i/o timeout", "network is unreachable", "timeout", "timed out", "connection reset", "no route to host", "unexpected eof", "tls handshake"]) {
        // Docker Hub is always there. Another name may just be misspelled.
        return match hub {
            true => Problem::new("Can't reach Docker Hub", "Check this Mac's internet connection, then try again."),
            false => Problem::new(format!("Can't reach {registry}"), "Check the name, and this Mac's internet connection."),
        };
    }
    Problem::new(format!("Couldn't pull {}", image.name()), message.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn name(typed: &str) -> String {
        Reference::parse(typed).map(|r| r.name()).unwrap_or_else(|e| format!("! {e}"))
    }

    #[test]
    fn names_as_people_type_them() {
        assert_eq!(name("nginx"), "nginx:latest");
        assert_eq!(name("  postgres:18-alpine "), "postgres:18-alpine");
        assert_eq!(name("docker pull redis:8"), "redis:8");
        assert_eq!(name("docker pull --platform=linux/amd64 redis"), "redis:latest");
        assert_eq!(name("bitnami/redis"), "bitnami/redis:latest");
        assert_eq!(name("docker.io/library/nginx:1"), "nginx:1");
        assert_eq!(name("ghcr.io/me/app:v1.2"), "ghcr.io/me/app:v1.2");
        assert_eq!(name("localhost:5000/app"), "localhost:5000/app:latest");
        assert_eq!(name("https://hub.docker.com/_/nginx"), "nginx:latest");
        assert_eq!(name("https://hub.docker.com/r/grafana/grafana/"), "grafana/grafana:latest");
        let digest = format!("nginx@sha256:{}", "a".repeat(64));
        assert_eq!(name(&digest), digest);
        for wrong in ["", "   ", "Nginx", "nginx alpine", "nginx:", "nginx:a b", "nginx:é", "-x", "a//b", "nginx@sha256:12", "ghcr.io/", "/nginx"] {
            assert!(name(wrong).starts_with("! "), "{wrong:?} became {}", name(wrong));
        }
    }

    #[test]
    fn a_pull_always_asks_for_one_tag() {
        let r = |t: &str| Reference::parse(t).unwrap();
        assert_eq!(r("nginx").request(None), "/images/create?fromImage=nginx&tag=latest");
        assert_eq!(r("localhost:5000/a/b:1").request(Some("linux/amd64")), "/images/create?fromImage=localhost%3A5000%2Fa%2Fb&tag=1&platform=linux%2Famd64");
        assert!(r(&format!("nginx:1@sha256:{}", "b".repeat(64))).request(None).contains("&tag=sha256%3Abbbb"));
        assert_eq!(r("nginx").page().unwrap(), "https://hub.docker.com/_/nginx/tags");
        assert_eq!(r("ghcr.io/me/app").page(), None);
        assert_eq!((r("nginx").login(), r("ghcr.io/me/app").login()), ("docker login".into(), "docker login ghcr.io".into()));
    }

    #[test]
    fn follows_docker_layer_by_layer() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut p = Pull::default();
        assert_eq!(p.progress(start).note, "Asking the registry");
        let layer = |status: &str, id: &str, detail: Value| json!({"status": status, "id": id, "progressDetail": detail});
        p.line(&json!({"status": "Pulling from library/x", "id": "latest"}), start);
        for id in ["a", "b", "c"] {
            p.line(&layer("Pulling fs layer", id, json!({})), start);
        }
        p.line(&layer("Already exists", "base", json!({})), start);
        p.line(&layer("Downloading", "a", json!({"current": 0, "total": 40_000_000})), at(100));
        let first = p.progress(at(100));
        assert_eq!((first.parts.len(), first.parts[0].stage, first.parts[3].text.as_str()), (4, Stage::Working, "Already here"));
        assert!(first.note.starts_with("0 B so far"), "{}", first.note);
        p.line(&layer("Downloading", "a", json!({"current": 20_000_000, "total": 40_000_000})), at(1100));
        let half = p.progress(at(1100));
        assert!(half.note.contains("MB/s"), "{}", half.note);
        // A big layer turns up late. The bar must not go back.
        p.line(&layer("Downloading", "b", json!({"current": 0, "total": 400_000_000})), at(1200));
        p.line(&layer("Downloading", "c", json!({"current": 0, "total": 1_000})), at(1200));
        let later = p.progress(at(1200));
        assert!(later.fraction >= half.fraction);
        assert!(later.note.starts_with("20 MB of 440 MB"), "{}", later.note);
        assert!(later.note.ends_with("left"), "{}", later.note);
        for id in ["a", "b", "c"] {
            p.line(&layer("Download complete", id, json!({"hidecounts": true})), at(1300));
            p.line(&layer("Extracting", id, json!({"current": 1, "units": "s"})), at(1400));
        }
        assert_eq!(p.progress(at(1400)).note, "Unpacking");
        for id in ["a", "b", "c"] {
            p.line(&layer("Pull complete", id, json!({"hidecounts": true})), at(1500));
        }
        assert!(p.progress(at(1500)).fraction.unwrap() > 0.99);
        assert!(!p.up_to_date);
        p.line(&json!({"status": "Status: Image is up to date for x:latest"}), at(1600));
        assert!(p.up_to_date);
    }

    #[test]
    fn only_a_refusal_is_worth_a_login() {
        let r = |m: &str| wants_login(&Fault::Refused { status: 500, message: m.into() });
        assert!(r("error from registry: denied\ndenied") && r("pull access denied for x, repository does not exist or may require 'docker login'") && r("toomanyrequests: You have reached your unauthenticated pull rate limit"));
        assert!(!r("docker.io/library/nginx:nope: not found") && !r("dial tcp: lookup x: no such host") && !wants_login(&Fault::Canceled));
    }

    #[test]
    fn errors_say_what_to_do() {
        // As Docker 29 words them.
        let e = |image: &str, message: &str| explain(&Fault::Refused { status: 500, message: message.into() }, &Reference::parse(image).unwrap(), None);
        let title = |image: &str, message: &str| e(image, message).title;
        assert_eq!(title("nosuch", "pull access denied for nosuch, repository does not exist or may require 'docker login'"), "There's no nosuch on Docker Hub, or it's private");
        let p = e("nginx:nope", "failed to resolve reference \"docker.io/library/nginx:nope\": docker.io/library/nginx:nope: not found");
        assert_eq!((p.title.as_str(), p.remedy), ("nginx has no tag “nope”", Some(Remedy::Open("https://hub.docker.com/_/nginx/tags".into()))));
        assert_eq!(e("ghcr.io/no/such", "error from registry: denied\ndenied").remedy, Some(Remedy::Copy("docker login ghcr.io".into())));
        assert_eq!(title("quay.io/no/such", "unknown: failed to resolve reference \"quay.io/no/such:latest\": unexpected status from HEAD request to https://quay.io/v2/no/such/manifests/latest: 401 Unauthorized"), "quay.io wants a login for quay.io/no/such");
        assert_eq!(title("no.such.example/foo", "failed to do request: Head \"https://no.such.example/v2/foo/manifests/latest\": dial tcp: lookup no.such.example on 192.168.64.1:53: no such host"), "Can't reach no.such.example");
        assert_eq!(title("nginx", "failed to do request: Head \"https://registry-1.docker.io/v2/library/nginx/manifests/latest\": dial tcp: lookup registry-1.docker.io on 192.168.64.1:53: no such host"), "Can't reach Docker Hub");
        assert_eq!(title("localhost:5999/foo", "Head \"https://localhost:5999/v2/foo/manifests/latest\": dial tcp [::1]:5999: connect: connection refused"), "Nothing answers at localhost:5999");
        assert_eq!(e("x", "no matching manifest for linux/arm64/v8 in the manifest list entries: no match for platform in manifest: not found").remedy, Some(Remedy::Intel));
        assert_eq!(title("nginx", "toomanyrequests: You have reached your unauthenticated pull rate limit. https://www.docker.com/increase-rate-limit"), "Docker Hub doesn't let you pull more right now");
        assert_eq!(e("nginx", "write /var/lib/docker/x: no space left on device").remedy, Some(Remedy::CleanUp));
        assert_eq!(title("nginx", "something new"), "Couldn't pull nginx:latest");
        assert_eq!(explain(&Fault::Off, &Reference::parse("a").unwrap(), None).hint, "Firdock isn't running");
    }
}
