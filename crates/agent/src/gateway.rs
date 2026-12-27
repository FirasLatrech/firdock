// `-p 8080:80` publishes a port to every address of the Docker host, so containers reach it at the gateway of
// their network. Testcontainers does that when it runs in a container itself. Here Docker publishes such a port
// to the VM's 127.0.0.1 (`ip` in image/daemon.json), and containers were refused.
//
// This opens it for them, and for nobody else: firdock-init sends nothing here that came from the Mac's virtual
// network. What someone published to 127.0.0.1 themselves stays closed, as with Docker everywhere.
use serde_json::Value;

const CHAIN: &str = "FIRDOCK-GATEWAY";

/// How a container was made. Docker's list doesn't tell a port that was published to 127.0.0.1 from one that
/// ended up there.
pub fn settings(id: &str) -> Value {
    std::fs::read(format!("/var/lib/docker/containers/{id}/hostconfig.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Whether nobody said to which address this port is published. In doubt it stays closed.
fn anywhere(settings: &Value, port: &str, public: u64) -> bool {
    let free = |b: &Value| b["HostIp"].as_str().is_none_or(str::is_empty);
    let Some(wanted) = settings["PortBindings"].as_object() else { return false };
    match wanted.get(port).and_then(Value::as_array) {
        Some(b) if !b.is_empty() => match b.iter().find(|b| b["HostPort"] == public.to_string()) {
            Some(b) => free(b),
            // A range, or whatever port was free.
            None => b.iter().all(free),
        },
        _ => settings["PublishAllPorts"] == true,
    }
}

/// The rules for the containers on Docker's default network. On all others Docker publishes to every address.
pub fn rules(containers: &[&Value], settings: impl Fn(&str) -> Value) -> String {
    let mut rules = format!(":{CHAIN} - [0:0]\n");
    for c in containers {
        let ports: Vec<&Value> = c["Ports"].as_array().into_iter().flatten().filter(|p| p["IP"] == "127.0.0.1").collect();
        let (Some(ip), Some(id), false) = (c["NetworkSettings"]["Networks"]["bridge"]["IPAddress"].as_str(), c["Id"].as_str(), ports.is_empty()) else { continue };
        if ip.parse::<std::net::Ipv4Addr>().is_err() {
            continue;
        }
        let settings = settings(id);
        for p in ports {
            let (Some(public), Some(private), Some(proto @ ("tcp" | "udp"))) = (p["PublicPort"].as_u64(), p["PrivatePort"].as_u64(), p["Type"].as_str()) else { continue };
            if anywhere(&settings, &format!("{private}/{proto}"), public) {
                rules += &format!("-A {CHAIN} -p {proto} --dport {public} -j DNAT --to-destination {ip}:{private}\n");
            }
        }
    }
    rules
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn container(id: &str, network: &str, ports: Value) -> Value {
        json!({"Id": id, "NetworkSettings": {"Networks": {network: {"IPAddress": "172.17.0.2"}}}, "Ports": ports})
    }

    #[test]
    fn only_what_was_published_to_nowhere_in_particular_is_open() {
        let port = |ip: &str, public: u16, proto: &str| json!({"IP": ip, "PublicPort": public, "PrivatePort": 80, "Type": proto});
        let c = container("a", "bridge", json!([port("127.0.0.1", 8080, "tcp"), port("127.0.0.1", 8081, "tcp"), port("0.0.0.0", 8082, "tcp"), port("127.0.0.1", 5353, "udp"), {"PrivatePort": 9, "Type": "tcp"}]));
        let bindings = json!({"PortBindings": {"80/tcp": [{"HostIp": "", "HostPort": "8080"}, {"HostIp": "127.0.0.1", "HostPort": "8081"}, {"HostIp": "0.0.0.0", "HostPort": "8082"}], "80/udp": [{"HostIp": "", "HostPort": "5353"}]}});
        assert_eq!(rules(&[&c], |_| bindings.clone()), ":FIRDOCK-GATEWAY - [0:0]\n-A FIRDOCK-GATEWAY -p tcp --dport 8080 -j DNAT --to-destination 172.17.0.2:80\n-A FIRDOCK-GATEWAY -p udp --dport 5353 -j DNAT --to-destination 172.17.0.2:80\n");
        // Its settings can't be read, or it's on a network where 127.0.0.1 was somebody's wish.
        assert_eq!(rules(&[&c], |_| Value::Null), ":FIRDOCK-GATEWAY - [0:0]\n");
        let own = container("b", "mine", c["Ports"].clone());
        assert_eq!(rules(&[&own], |_| bindings.clone()), ":FIRDOCK-GATEWAY - [0:0]\n");
    }

    #[test]
    fn ports_that_docker_chose() {
        let any = json!({"PortBindings": {}, "PublishAllPorts": true});
        assert!(anywhere(&any, "80/tcp", 32768));
        let free = |ip: &str| json!({"PortBindings": {"80/tcp": [{"HostIp": ip, "HostPort": ""}]}});
        assert!(anywhere(&free(""), "80/tcp", 32768) && !anywhere(&free("127.0.0.1"), "80/tcp", 32768));
        let both = json!({"PortBindings": {"80/tcp": [{"HostIp": "", "HostPort": "8000-8010"}, {"HostIp": "127.0.0.1", "HostPort": ""}]}});
        assert!(!anywhere(&both, "80/tcp", 8003), "it can't be told which of the two this is");
        assert!(!anywhere(&json!({"PortBindings": {}}), "80/tcp", 1) && !anywhere(&json!({}), "80/tcp", 1));
    }
}
