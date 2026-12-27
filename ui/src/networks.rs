//! Docker's networks: what there is, who is on them under which names, and changing that.
use crate::data;
use serde_json::{json, Value};

#[derive(Clone, PartialEq, Debug)]
pub struct Network {
    pub id: String,
    pub name: String,
    pub driver: String,
    /// Each subnet with its gateway.
    pub subnets: Vec<(String, String)>,
    /// Nothing on it reaches the outside.
    pub internal: bool,
    /// The Compose project that made it.
    pub project: Option<String>,
    /// Unix seconds.
    pub created: Option<u64>,
}

impl Network {
    /// Docker makes these itself and doesn't let go of them.
    pub fn built_in(&self) -> bool {
        matches!(self.name.as_str(), "bridge" | "host" | "none")
    }

    /// Whether containers can come and go. The VM's own network and none at all are for life.
    pub fn joinable(&self) -> bool {
        !matches!(self.driver.as_str(), "host" | "null")
    }
}

/// A container's place on a network. Without an address while it doesn't run.
#[derive(Clone, PartialEq, Debug)]
pub struct Place {
    pub network: String,
    pub address: String,
    pub address6: String,
}

/// From an entry of Docker's list of containers.
pub fn places(container: &Value) -> Vec<Place> {
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let all = container["NetworkSettings"]["Networks"].as_object();
    let mut all: Vec<Place> = all.into_iter().flat_map(|n| n.values()).map(|n| Place { network: s(&n["NetworkID"]), address: s(&n["IPAddress"]), address6: s(&n["GlobalIPv6Address"]) }).collect();
    all.sort_by(|a, b| a.network.cmp(&b.network));
    all
}

/// Docker's list, with its own networks at the end. None if this isn't a list, so nothing is known.
pub fn parse(list: &Value) -> Option<Vec<Network>> {
    let mut all: Vec<Network> = list
        .as_array()?
        .iter()
        .filter_map(|n| {
            let s = |v: &Value| v.as_str().unwrap_or("").to_string();
            Some(Network {
                id: n["Id"].as_str()?.to_string(),
                name: s(&n["Name"]),
                driver: s(&n["Driver"]),
                subnets: n["IPAM"]["Config"].as_array().into_iter().flatten().map(|c| (s(&c["Subnet"]), s(&c["Gateway"]))).filter(|(s, _)| !s.is_empty()).collect(),
                internal: n["Internal"] == true,
                project: n["Labels"]["com.docker.compose.project"].as_str().map(String::from),
                created: n["Created"].as_str().and_then(crate::logs::parse_rfc3339).map(|n| (n / 1_000_000_000) as u64),
            })
        })
        .collect();
    all.sort_by_key(|n| (n.built_in(), n.name.to_lowercase()));
    Some(all)
}

/// Asks Docker itself, for an engine that doesn't pass the list on yet.
pub fn load() -> Result<Vec<Network>, String> {
    let list: Value = serde_json::from_slice(&data::docker("GET", "/networks")?).unwrap_or_default();
    parse(&list).ok_or("Docker didn't say which networks there are".into())
}

/// The names under which others find a container, by network. Its ID is one too, but nobody uses it.
pub fn names(container: &str) -> Vec<(String, Vec<String>)> {
    let v: Value = data::docker("GET", &format!("/containers/{container}/json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    parse_names(&v)
}

fn parse_names(container: &Value) -> Vec<(String, Vec<String>)> {
    let id = container["Id"].as_str().unwrap_or("");
    let all = container["NetworkSettings"]["Networks"].as_object();
    all.into_iter()
        .flat_map(|n| n.values())
        .map(|n| {
            let mut names: Vec<String> = n["DNSNames"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|n| !id.starts_with(n)).map(String::from).collect();
            // The short one that Compose gives comes before the long one.
            names.sort_by_key(|n| (n.len(), n.clone()));
            names.dedup();
            (n["NetworkID"].as_str().unwrap_or("").to_string(), names)
        })
        .collect()
}

/// What's wrong with a name for a new network, if anything.
pub fn check_name(name: &str, all: &[Network]) -> Option<&'static str> {
    let fine = |c: char| c.is_ascii_alphanumeric() || "_.-".contains(c);
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) || !name.chars().all(fine) {
        return Some("Use letters, digits, dashes, dots and underscores, and start with a letter or digit.");
    }
    all.iter().any(|n| n.name == name).then_some("There is a network with this name already.")
}

/// What's wrong with a subnet, if anything. None is fine too: then Docker picks one.
pub fn check_subnet(subnet: &str) -> Option<&'static str> {
    if subnet.is_empty() {
        return None;
    }
    let Some((address, bits)) = subnet.split_once('/') else { return Some("Add how many bits are fixed, like in 10.50.0.0/24.") };
    let (Ok(address), Ok(bits)) = (address.parse::<std::net::Ipv4Addr>(), bits.parse::<u32>()) else { return Some("Write it like 10.50.0.0/24.") };
    if !(8..=29).contains(&bits) {
        return Some("Leave room for a few containers: between /8 and /29.");
    }
    (u32::from(address) << bits != 0).then_some("The part after the fixed bits has to be zero, like in 10.50.0.0/24.")
}

pub fn create(name: &str, subnet: &str, internal: bool) -> Result<String, String> {
    let config = if subnet.is_empty() { json!([]) } else { json!([{"Subnet": subnet}]) };
    let body = json!({"Name": name, "Driver": "bridge", "Attachable": true, "Internal": internal, "IPAM": {"Driver": "default", "Config": config}});
    let answer = data::docker_send("POST", "/networks/create", &body.to_string()).map_err(|e| explain(&e))?;
    let v: Value = serde_json::from_slice(&answer).unwrap_or_default();
    Ok(v["Id"].as_str().unwrap_or("").to_string())
}

pub fn delete(id: &str) -> Result<(), String> {
    data::docker("DELETE", &format!("/networks/{id}")).map(|_| ()).map_err(|e| explain(&e))
}

/// Connects a container. Others then find it by its service's name too, as if Compose had done it.
pub fn connect(network: &str, container: &str, service: Option<&str>) -> Result<(), String> {
    let mut body = json!({"Container": container});
    if let Some(s) = service {
        body["EndpointConfig"] = json!({"Aliases": [s]});
    }
    data::docker_send("POST", &format!("/networks/{network}/connect"), &body.to_string()).map(|_| ()).map_err(|e| explain(&e))
}

pub fn disconnect(network: &str, container: &str) -> Result<(), String> {
    data::docker_send("POST", &format!("/networks/{network}/disconnect"), &json!({"Container": container}).to_string()).map(|_| ()).map_err(|e| explain(&e))
}

// Docker's words for what people can run into, with what to do about it.
fn explain(e: &str) -> String {
    let e2 = e.to_lowercase();
    if e2.contains("fully subnetted") || e2.contains("non-overlapping") {
        "Docker has no free subnet left. Enter one yourself, like 10.50.0.0/24, or delete networks you don't need.".into()
    } else if e2.contains("overlaps") {
        "Another network already uses these addresses. Enter a different subnet.".into()
    } else if e2.contains("active endpoints") {
        "Containers are still connected to it. Disconnect them first.".into()
    } else if e2.contains("already exists in network") {
        "It's on this network already.".into()
    } else if e2.contains("sharing network namespace") || e2.contains("private (none) mode") {
        "This container uses the VM's or another container's network, so it can't join others.".into()
    } else {
        e.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks_as_docker_lists_them() {
        let all = parse(&json!([
            {"Name": "none", "Id": "3", "Driver": "null", "IPAM": {"Config": null}, "Labels": {}},
            {"Name": "bridge", "Id": "1", "Driver": "bridge", "IPAM": {"Config": [{"Subnet": "172.17.0.0/16", "Gateway": "172.17.0.1"}]}},
            {"Name": "shop_default", "Id": "2", "Created": "2026-12-27T10:02:12.695046887Z", "Driver": "bridge", "Internal": true, "IPAM": {"Config": [{"Subnet": "172.18.0.0/16"}]}, "Labels": {"com.docker.compose.project": "shop"}},
        ]))
        .unwrap();
        assert_eq!(all.iter().map(|n| (n.name.as_str(), n.built_in(), n.joinable())).collect::<Vec<_>>(), [("shop_default", false, true), ("bridge", true, true), ("none", true, false)]);
        let shop = &all[0];
        assert_eq!((shop.project.as_deref(), shop.internal, shop.created, &shop.subnets[..]), (Some("shop"), true, Some(1798365732), &[("172.18.0.0/16".to_string(), String::new())][..]));
        assert!(parse(&Value::Null).is_none() && parse(&json!([])).unwrap().is_empty());
    }

    #[test]
    fn where_a_container_is_and_what_it_is_called_there() {
        let c = json!({"Id": "894e4a05bceb363a", "NetworkSettings": {"Networks": {
            "shop_default": {"NetworkID": "n2", "IPAddress": "172.18.0.3", "GlobalIPv6Address": "", "DNSNames": ["shop-db-1", "db", "894e4a05bceb", "db"]},
            "bridge": {"NetworkID": "n1", "IPAddress": "", "DNSNames": null},
        }}});
        assert_eq!(places(&c).iter().map(|p| (p.network.as_str(), p.address.as_str())).collect::<Vec<_>>(), [("n1", ""), ("n2", "172.18.0.3")]);
        let mut names = parse_names(&c);
        names.sort();
        assert_eq!(names, [("n1".to_string(), vec![]), ("n2".to_string(), vec!["db".to_string(), "shop-db-1".to_string()])]);
        assert!(places(&json!({})).is_empty() && parse_names(&Value::Null).is_empty());
    }

    #[test]
    fn new_networks_are_checked_before_docker_is_asked() {
        let all = parse(&json!([{"Name": "shop", "Id": "1"}])).unwrap();
        assert!(check_name("my_net-1.x", &all).is_none());
        for bad in ["", "-a", "a b", "é", "shop"] {
            assert!(check_name(bad, &all).is_some(), "{bad}");
        }
        for fine in ["", "10.50.0.0/24", "172.30.0.0/16", "192.168.8.8/29"] {
            assert_eq!(check_subnet(fine), None, "{fine}");
        }
        for bad in ["10.50.0.0", "10.50.0/24", "10.50.0.1/24", "10.0.0.0/30", "10.0.0.0/99", "::1/64", "x/24"] {
            assert!(check_subnet(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn errors_say_what_to_do() {
        assert!(explain("invalid pool request: Pool overlaps with other one on this address space").contains("different subnet"));
        assert!(explain("all predefined address pools have been fully subnetted").contains("10.50.0.0/24"));
        assert!(explain("error while removing network: network x has active endpoints (name:\"web\" id:\"1\")").contains("Disconnect them first"));
        assert_eq!(explain("something else"), "something else");
    }
}
