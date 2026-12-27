//! Making a container again from a newer image, with everything else as it was. The old one is only deleted once
//! the new one runs; until then it can come back.
use crate::docker::{self, enc, Body, Fault};
use crate::inspect;
use crate::pull::{self, Reference};
use crate::work::{sentence, About, Done, Outcome, Problem, Report};
use serde_json::Value;
use std::time::Duration;

/// How long the new one has to stay up before the old one goes.
const PROOF: Duration = Duration::from_secs(3);

fn name_of(c: &Value) -> String {
    c["Name"].as_str().unwrap_or("").trim_start_matches('/').to_string()
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

/// What a container wrote inside itself, outside volumes, which doesn't move to the new one.
pub fn written_inside(id: &str) -> u64 {
    docker::call("GET", &format!("/containers/{id}/json?size=1"), None).ok().and_then(|c| c["SizeRw"].as_u64()).unwrap_or(0)
}

/// The processor a container was made for, if that isn't this Mac's. The new one has to be for the same.
fn platform(c: &Value, image: &Value) -> Option<String> {
    let exact = &c["ImageManifestDescriptor"]["platform"];
    let (arch, variant) = match exact["architecture"].as_str() {
        Some(a) => (a, text(&exact["variant"])),
        None => (text(&image["Architecture"]), text(&image["Variant"])),
    };
    match (arch, variant) {
        ("" | "arm64", _) => None,
        (a, "") => Some(format!("linux/{a}")),
        (a, v) => Some(format!("linux/{a}/{v}")),
    }
}

/// Why the new container isn't good enough to delete the old one, if it isn't. One that ends and is started again
/// and again also runs, when it's looked at in the right moment.
fn trouble(c: &Value) -> Option<String> {
    let state = &c["State"];
    if state["Running"] != true || state["Restarting"] == true {
        return Some(format!("The new version stopped right away with exit code {}", state["ExitCode"]));
    }
    (c["RestartCount"].as_u64() != Some(0)).then(|| "The new version keeps stopping".to_string())
}

pub fn run(id: &str, report: &Report) -> Outcome {
    let get = |path: String| docker::call("GET", &path, None);
    let old = get(format!("/containers/{id}/json"))?;
    let name = name_of(&old);
    let couldnt = |why: String| Problem::new(format!("Couldn't make {name} again"), why);
    if old["HostConfig"]["AutoRemove"] == true {
        return Err(couldnt("It's deleted as soon as it stops, so there would be no way back. Run its image again instead.".into()));
    }
    let image = text(&old["Config"]["Image"]).to_string();
    let reference = Reference::parse(&image).ok().filter(|r| r.digest.is_none() && !image.starts_with("sha256:"));
    let Some(reference) = reference else { return Err(couldnt(format!("Its image, {image}, is one fixed version. There can't be a newer one."))) };
    let old_image = get(format!("/images/{}/json", text(&old["Image"]))).unwrap_or_default();
    let platform = platform(&old, &old_image);
    pull::run(&reference, platform.as_deref(), report)?;
    let new_image = get(format!("/images/{}/json", enc(&reference.name())))?;
    if new_image["Id"] == old["Image"] {
        return Ok(format!("{name} already runs the newest {}", reference.name()).into());
    }

    let ran = old["State"]["Running"] == true;
    let order = |path: String| docker::request("POST", &path, &[], Body::Nothing, &report.cancel).and_then(|r| r.rest()).map(|_| ());
    // Past this point nothing is canceled half way: it's done, or undone.
    let must = |method: &str, path: String| docker::call(method, &path, None).map(|_| ());
    if report.cancel.canceled() {
        return Err(Fault::Canceled.into());
    }
    report.note(format!("Stopping {name}"));
    if ran {
        if let Err(f) = order(format!("/containers/{id}/stop")) {
            // Docker goes on stopping it when nobody waits for that any more, and only then can it be started.
            let _ = must("POST", format!("/containers/{id}/stop"));
            let _ = must("POST", format!("/containers/{id}/start"));
            return Err(couldnt(sentence(&f.to_string())));
        }
    }
    let aside = format!("{name}-before-update");
    let back = |made: Option<&str>| {
        if let Some(new) = made {
            let _ = must("DELETE", format!("/containers/{new}?force=1"));
        }
        let _ = must("POST", format!("/containers/{id}/rename?name={}", enc(&name)));
        if ran {
            let _ = must("POST", format!("/containers/{id}/start"));
        }
    };
    if let Err(f) = must("POST", format!("/containers/{id}/rename?name={}", enc(&aside))) {
        back(None);
        return Err(couldnt(sentence(&f.to_string())));
    }
    report.note(format!("Starting the new {name}"));
    let body = inspect::create_again(&old, &old_image);
    let same = platform.map(|p| format!("&platform={}", enc(&p))).unwrap_or_default();
    let made = match docker::call("POST", &format!("/containers/create?name={}{same}", enc(&name)), Some(&body)) {
        Ok(v) => text(&v["Id"]).to_string(),
        Err(f) => {
            back(None);
            return Err(couldnt(format!("{} The old one is back.", sentence(&f.to_string()))));
        }
    };
    if ran {
        if let Err(f) = must("POST", format!("/containers/{made}/start")) {
            back(Some(&made));
            return Err(couldnt(format!("The new one didn't start: {} The old one runs again.", sentence(&f.to_string()))));
        }
        // A new version may refuse the old one's data, and end right after it started.
        std::thread::sleep(PROOF);
        if let Some(why) = trouble(&get(format!("/containers/{made}/json")).unwrap_or_default()) {
            back(Some(&made));
            return Err(couldnt(format!("{why}, so the old one runs again.")));
        }
    }
    // Without its volumes, which the new one has now. If this fails, it's only left over.
    let _ = must("DELETE", format!("/containers/{id}"));
    Ok(Done { words: format!("{name} runs the newest {}", reference.name()), made: Some(About::Container(made)) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_new_version_that_stays_up_replaces_the_old_one() {
        let c = |running: bool, restarting: bool, restarts: u64| json!({"State": {"Running": running, "Restarting": restarting, "ExitCode": 3}, "RestartCount": restarts});
        assert_eq!(trouble(&c(true, false, 0)), None);
        assert_eq!(trouble(&c(false, false, 0)).unwrap(), "The new version stopped right away with exit code 3");
        assert!(trouble(&c(true, true, 1)).is_some());
        assert_eq!(trouble(&c(true, false, 1)).unwrap(), "The new version keeps stopping", "it runs, but not for the first time");
        assert!(trouble(&Value::Null).is_some(), "no answer is no proof");
    }

    #[test]
    fn the_processor_stays_the_same() {
        let made_for = |arch: &str, variant: &str| json!({"ImageManifestDescriptor": {"platform": {"os": "linux", "architecture": arch, "variant": variant}}});
        let image = json!({"Architecture": "amd64"});
        assert_eq!(platform(&made_for("amd64", ""), &Value::Null).as_deref(), Some("linux/amd64"));
        assert_eq!(platform(&made_for("arm", "v7"), &image).as_deref(), Some("linux/arm/v7"));
        assert_eq!(platform(&made_for("arm64", "v8"), &image), None, "the container knows better than its image, which can be for both");
        assert_eq!(platform(&json!({}), &image).as_deref(), Some("linux/amd64"));
    }
}
