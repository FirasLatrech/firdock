// Which app this build is, fixed at build time like Firkit:
// - Firdock (daily): built by scripts/release.sh with FIRDOCK_CHANNEL=stable, lives in /Applications,
//   keeps its data in ~/.firdock and updates itself.
// - Firdock Dev (testing): every other build, keeps its data in ~/.firdock-dev and never updates.
// Both can run at the same time: different data, sockets, DNS port and Docker context.
#![allow(dead_code)]

pub fn stable() -> bool {
    option_env!("FIRDOCK_CHANNEL") == Some("stable")
}

pub fn name() -> &'static str {
    if stable() { "Firdock" } else { "Firdock Dev" }
}

/// `FIRDOCK_HOME` wins, for isolated runs.
pub fn home() -> String {
    std::env::var("FIRDOCK_HOME").unwrap_or_else(|_| {
        let user = std::env::var("HOME").unwrap_or_default();
        if stable() { format!("{user}/.firdock") } else { format!("{user}/.firdock-dev") }
    })
}

pub fn dns_port() -> u16 {
    if stable() { 15353 } else { 15354 }
}

/// Where kubectl finds the cluster on this Mac.
pub fn k8s_port() -> u16 {
    if stable() { 36443 } else { 36444 }
}

/// The Docker context `firdock setup` creates, and the Kubernetes one.
pub fn context() -> &'static str {
    if stable() { "firdock" } else { "firdock-dev" }
}
