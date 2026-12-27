// The containers, images, volumes and networks the app shows. Asking Docker for them is expensive and would keep
// the VM awake, so that's only done after the VM said something changed. While Docker isn't running
// nothing can change, so the last lists are saved and stay right until it runs again.
use crate::daemon::{docker_ask, docker_get};
use crate::vm::Vm;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

struct Kind {
    name: &'static str,
    /// The guest's counter that moves when this list changes.
    counter: &'static str,
    path: &'static str,
    max_age: Duration,
}

const KINDS: [Kind; 4] = [
    // Docker words a container's status by age ("Up 5 minutes"), so this list is only good for so long.
    Kind { name: "containers", counter: "changes", path: "/containers/json?all=1", max_age: Duration::from_secs(60) },
    Kind { name: "images", counter: "images", path: "/images/json", max_age: Duration::MAX },
    Kind { name: "volumes", counter: "volumes", path: "/volumes", max_age: Duration::MAX },
    Kind { name: "networks", counter: "networks", path: "/networks", max_age: Duration::MAX },
];

#[derive(Default)]
struct Kept {
    saved: Option<Value>,
    live: HashMap<&'static str, (u64, Instant, Arc<Value>)>,
}

pub struct Lists {
    file: String,
    kept: Mutex<Kept>,
}

impl Lists {
    pub fn load(file: String) -> Lists {
        let saved = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).filter(|v| v["containers"].is_array());
        Lists { file, kept: Mutex::new(Kept { saved, live: HashMap::new() }) }
    }

    /// The machines, or the cluster, as they were when the VM last ran.
    pub async fn last(&self, what: &str) -> Value {
        self.kept.lock().await.saved.as_ref().map_or(Value::Null, |s| s[what].clone())
    }

    /// The lists, or None when Docker would have to be started to know them.
    pub async fn get(&self, vm: Option<&Vm>, guest: &Value, kinds: &[&str]) -> Option<Value> {
        // One lock for the whole answer, so callers that arrive together ask Docker once.
        let mut kept = self.kept.lock().await;
        let live = guest["docker"] == true && guest["changes"].as_u64().is_some_and(|c| c > 0);
        let Some(vm) = vm.filter(|_| live) else {
            let saved = kept.saved.as_ref()?;
            return Some(kinds.iter().map(|k| (k.to_string(), saved[*k].clone())).collect::<serde_json::Map<_, _>>().into());
        };
        // Docker is running, so from here on what was saved is history.
        if kept.saved.take().is_some() {
            let _ = std::fs::remove_file(&self.file);
        }
        let mut out = serde_json::Map::new();
        for k in KINDS.iter().filter(|k| kinds.contains(&k.name)) {
            let counter = guest[k.counter].as_u64().unwrap_or(0);
            let fresh = kept.live.get(k.name).filter(|(c, at, _)| *c == counter && at.elapsed() < k.max_age).map(|(_, _, v)| v.clone());
            let list = match fresh {
                Some(v) => v,
                None => {
                    let v = Arc::new(docker_get(vm, k.path).await?);
                    kept.live.insert(k.name, (counter, Instant::now(), v.clone()));
                    v
                }
            };
            out.insert(k.name.into(), (*list).clone());
        }
        Some(out.into())
    }

    /// What Docker would reply while the VM sleeps, for the few questions whose answer can't change then.
    pub async fn answer(&self, path: &str, head_only: bool) -> Option<String> {
        let kept = self.kept.lock().await;
        let saved = kept.saved.as_ref()?;
        let docker = saved["ping"].as_str().filter(|p| p.to_lowercase().contains("api-version"))?;
        let (kind, body) = match path {
            "/_ping" => ("text/plain; charset=utf-8", "OK".to_string()),
            "/containers/json" => ("application/json", "[]\n".to_string()),
            "/containers/json?all=1" => ("application/json", format!("{}\n", saved["containers"])),
            _ => return None,
        };
        let head = format!("HTTP/1.1 200 OK\r\n{docker}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        Some(if head_only { head } else { head + &body })
    }

    /// Keeps the lists for while the VM is off. Anything that can't be read now is asked for again later.
    pub async fn save(&self, vm: &Vm, guest: &Value) {
        let all = KINDS.map(|k| k.name);
        let Some(mut lists) = self.get(Some(vm), guest, &all).await else { return };
        lists["machines"] = json!(guest["machines"]);
        lists["k8s"] = json!(guest["k8s"]);
        // What still runs stops with the VM.
        for c in lists["containers"].as_array_mut().into_iter().flatten().filter(|c| ["running", "paused", "restarting"].iter().any(|s| c["State"] == *s)) {
            (c["State"], c["Status"], c["Ports"]) = ("exited".into(), "Exited".into(), json!([]));
        }
        // How Docker introduces itself, for `answer`.
        let kept = |h: &&str| ["api-version", "docker-experimental", "ostype", "server", "builder-version", "swarm"].iter().any(|k| h.to_lowercase().starts_with(&format!("{k}:")));
        if let Some((head, _)) = docker_ask(vm, "HEAD", "/_ping").await {
            lists["ping"] = head.lines().filter(kept).collect::<Vec<_>>().join("\r\n").into();
        }
        let tmp = format!("{}.tmp", self.file);
        if std::fs::write(&tmp, lists.to_string()).and_then(|_| std::fs::rename(&tmp, &self.file)).is_err() {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn saved_lists_answer_while_docker_is_off() {
        let file = std::env::temp_dir().join(format!("firdock-lists-{}.json", std::process::id())).display().to_string();
        std::fs::write(&file, r#"{"containers":[{"Id":"a"}],"images":[],"volumes":{"Volumes":[]},"machines":[{"name":"m"}]}"#).unwrap();
        let lists = Lists::load(file.clone());
        let asleep = json!({"docker": false});
        let got = lists.get(None, &asleep, &["containers"]).await.unwrap();
        assert_eq!(got, json!({"containers": [{"Id": "a"}]}));
        assert_eq!(lists.last("machines").await, json!([{"name": "m"}]));
        // It doesn't know how Docker introduces itself, so it can't speak for it.
        assert!(lists.answer("/containers/json", false).await.is_none());
        // Docker has been asked for but hasn't answered yet, so what was saved is still the best answer.
        assert!(lists.get(None, &json!({"docker": true, "changes": 0}), &["images"]).await.is_some());
        std::fs::write(&file, r#"{"containers":[{"Id":"a"}],"ping":"Api-Version: 1.54\r\nOstype: linux"}"#).unwrap();
        let lists = Lists::load(file.clone());
        let ps = lists.answer("/containers/json", false).await.unwrap();
        assert!(ps.starts_with("HTTP/1.1 200 OK\r\nApi-Version: 1.54\r\nOstype: linux\r\n") && ps.ends_with("\r\n\r\n[]\n"));
        assert!(lists.answer("/containers/json?all=1", false).await.unwrap().ends_with("[{\"Id\":\"a\"}]\n"));
        assert!(lists.answer("/_ping", true).await.unwrap().ends_with("\r\n\r\n"));
        assert!(lists.answer("/info", false).await.is_none());
        std::fs::write(&file, "half a file").unwrap();
        assert!(Lists::load(file.clone()).get(None, &asleep, &["containers"]).await.is_none());
        std::fs::remove_file(&file).unwrap();
        assert!(Lists::load(file).get(None, &asleep, &["containers"]).await.is_none());
    }
}
