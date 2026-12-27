// What Docker doesn't put right by itself after one of its programs has crashed.
use crate::state;
use serde_json::Value;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// By then dockerd listens to the new containerd, and the shims have given up telling what it missed.
const SETTLED: Duration = Duration::from_secs(5);

/// dockerd stops the containers that ran before it crashed, and takes those that end properly for stopped by hand.
/// So `unless-stopped` ones wouldn't come back.
pub async fn after_dockerd(ran: Vec<String>) {
    if crate::connect_docker(crate::down::Client::new(false)).await.is_err() {
        return;
    }
    for id in ran {
        let Some(c) = state::docker_get(&format!("/containers/{id}/json")).await else { continue };
        if should_run(&c) {
            eprintln!("agent: starting container {} again", c["Name"].as_str().unwrap_or(&id));
            post(&format!("/containers/{id}/start")).await;
        }
    }
}

fn should_run(c: &Value) -> bool {
    matches!(c["HostConfig"]["RestartPolicy"]["Name"].as_str(), Some("always" | "unless-stopped")) && c["State"]["Status"] == "exited"
}

/// A container that ends while containerd is away stays "running" for dockerd, and whoever waits for its end waits
/// for ever. Killing what's gone already makes dockerd look again.
pub async fn after_containerd() {
    tokio::time::sleep(SETTLED).await;
    for id in state::running_ids().into_iter().filter(|id| !state::is_alive(id)) {
        eprintln!("agent: container {id} ended while containerd was away");
        post(&format!("/containers/{id}/kill")).await;
    }
}

async fn post(path: &str) {
    let Ok(mut s) = tokio::net::UnixStream::connect(crate::DOCKER_SOCK).await else { return };
    let ask = format!("POST {path} HTTP/1.0\r\nHost: docker\r\nContent-Length: 0\r\n\r\n");
    if s.write_all(ask.as_bytes()).await.is_ok() {
        let _ = s.read_to_end(&mut Vec::new()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_what_should_run_is_started() {
        let c = |policy: &str, status: &str| json!({"HostConfig": {"RestartPolicy": {"Name": policy}}, "State": {"Status": status}});
        assert!(should_run(&c("unless-stopped", "exited")) && should_run(&c("always", "exited")));
        assert!(!should_run(&c("unless-stopped", "running")) && !should_run(&c("no", "exited")) && !should_run(&c("on-failure", "exited")));
    }
}
