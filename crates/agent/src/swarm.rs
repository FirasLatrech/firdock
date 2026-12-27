// A swarm service publishes its ports on the whole node, so Docker's list of containers doesn't have them. They
// lead to the Mac like any other.
use crate::state::docker_get;
use serde_json::{json, Value};

/// Whether Docker is part of a swarm. Then it starts containers on its own, restart policy or not.
pub fn active() -> bool {
    std::path::Path::new("/var/lib/docker/swarm/docker-state.json").exists()
}

/// The services with published ports, as if each were a container.
pub async fn services() -> Vec<Value> {
    if !active() {
        return Vec::new();
    }
    // On a node that doesn't manage the swarm this is an error, not a list.
    docker_get("/services").await.map(|s| published(&s)).unwrap_or_default()
}

fn published(services: &Value) -> Vec<Value> {
    let ports = |s: &Value| -> Vec<Value> {
        // Ports in "host" mode belong to a container, which has them in Docker's list.
        let ports = s["Endpoint"]["Ports"].as_array().into_iter().flatten().filter(|p| p["PublishMode"] != "host");
        ports.filter(|p| p["PublishedPort"].as_u64() > Some(0)).map(|p| json!({"IP": "127.0.0.1", "PublicPort": p["PublishedPort"], "Type": p["Protocol"]})).collect()
    };
    services.as_array().into_iter().flatten().map(ports).filter(|p| !p.is_empty()).map(|p| json!({"Ports": p})).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_of_services() {
        let port = |mode: &str, public: u16, proto: &str| json!({"Protocol": proto, "TargetPort": 80, "PublishedPort": public, "PublishMode": mode});
        let services = json!([
            {"ID": "a", "Endpoint": {"Ports": [port("ingress", 8080, "tcp"), port("host", 8081, "tcp"), port("ingress", 5353, "udp")]}},
            {"ID": "b", "Endpoint": {"Spec": {}}},
            {"ID": "c", "Endpoint": {"Ports": [port("host", 9000, "tcp")]}}
        ]);
        let want = json!([{"Ports": [{"IP": "127.0.0.1", "PublicPort": 8080, "Type": "tcp"}, {"IP": "127.0.0.1", "PublicPort": 5353, "Type": "udp"}]}]);
        assert_eq!(json!(published(&services)), want);
        assert!(published(&json!({"message": "This node is not a swarm manager."})).is_empty());
    }
}
