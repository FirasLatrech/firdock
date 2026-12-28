// An address on the Mac for every container and machine, when the VM has a network of its own
// (crates/firdock/src/network.rs). All of their ports are open there without being published, for the Mac only, and
// their names lead there: `psql -h db.firdock.local`.
//
// The Mac looks for all these addresses here, because this VM answers for the whole network (firdock-init). From there
// the kernel leads each to its container. Web pages still go through the domains proxy (edge.rs), which finds the right
// port and speaks HTTPS.
use crate::{edge, machines, state};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::net::Ipv4Addr;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// The Mac, this VM and the rest of what firdock-init calls the two of them.
const FIRST: u8 = 4;
const LAST: u8 = 254;
// Most containers of a test run are gone again before anyone could want their name.
const PATIENCE: Duration = Duration::from_millis(100);
/// Lets these connections pass Docker's own rules, which are against whatever isn't published.
pub const MARK: u32 = 0x0f1d_0003;

/// This VM's address on it.
pub static NETWORK: LazyLock<Option<Ipv4Addr>> = LazyLock::new(|| {
    let line = std::fs::read_to_string("/proc/cmdline").ok()?;
    line.split_whitespace().find_map(|w| w.strip_prefix("firdock.net="))?.parse().ok()
});
/// Name of a container or machine, and its address on the Mac. Kept for as long as it runs.
static GIVEN: Mutex<BTreeMap<String, Ipv4Addr>> = Mutex::new(BTreeMap::new());
/// Domains and the addresses they lead to.
static DOMAINS: Mutex<BTreeMap<String, Ipv4Addr>> = Mutex::new(BTreeMap::new());

/// One that gets an address: its name, where it is in here, and its domains.
struct Host {
    name: String,
    at: Ipv4Addr,
    domains: Vec<String>,
}

/// What the Mac's DNS server needs to know, or null.
pub fn domains() -> Value {
    NETWORK.map_or(Value::Null, |_| json!(*DOMAINS.lock().unwrap()))
}

fn at(network: Ipv4Addr, n: u8) -> Ipv4Addr {
    let [a, b, c, _] = network.octets();
    Ipv4Addr::new(a, b, c, n)
}

/// Gives everyone new an address that depends on the name, so a container that's made again usually has the same one.
/// With more of them than addresses, the last ones get none, and only their published ports are reached.
fn give(network: Ipv4Addr, given: &mut BTreeMap<String, Ipv4Addr>, names: &[&str]) {
    given.retain(|n, _| names.contains(&n.as_str()));
    let mut taken: HashSet<Ipv4Addr> = given.values().copied().collect();
    let count = u32::from(LAST - FIRST) + 1;
    for name in names {
        if given.contains_key(*name) {
            continue;
        }
        let wish = name.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
        let free = (0..count).map(|i| at(network, FIRST + (wish.wrapping_add(i) % count) as u8)).find(|a| !taken.contains(a));
        let Some(address) = free else { return };
        taken.insert(address);
        given.insert(name.to_string(), address);
    }
}

fn rules(vm: Ipv4Addr, ways: &[(Ipv4Addr, Ipv4Addr)]) -> String {
    let (mac, net, http, https) = (crate::address::mac(vm), at(vm, 0), edge::HTTP_PORT, edge::HTTPS_PORT);
    let elements: Vec<String> = ways.iter().map(|(from, to)| format!("{from} : {to}")).collect();
    let elements = if ways.is_empty() { String::new() } else { format!("elements = {{ {} }}", elements.join(", ")) };
    format!(
        "table ip firdock-own\ndelete table ip firdock-own\ntable ip firdock-own {{\n\
         map ways {{ type ipv4_addr : ipv4_addr; {elements} }}\n\
         chain arrives {{ type nat hook prerouting priority dstnat - 2; \
         iifname \"eth0\" ip saddr {mac} ip daddr {net}/24 ip daddr != {vm} jump own; }}\n\
         chain own {{ tcp dport 80 dnat to {vm}:{http}; tcp dport 443 dnat to {vm}:{https}; meta mark set {MARK} dnat to ip daddr map @ways; }}\n\
         chain nobody {{ type filter hook forward priority filter - 1; iifname \"eth0\" ip daddr {net}/24 meta l4proto tcp reject with tcp reset; \
         iifname \"eth0\" ip daddr {net}/24 reject; }}\n}}\n"
    )
}

/// The containers and machines that run and have an address in here.
fn hosts() -> Vec<Host> {
    let containers = state::containers();
    let mut hosts: Vec<Host> = containers
        .iter()
        .filter_map(|c| {
            let at = c["NetworkSettings"]["Networks"].as_object()?.values().find_map(|n| n["IPAddress"].as_str()?.parse().ok())?;
            Some(Host { name: c["Names"][0].as_str()?.to_string(), at, domains: edge::domains(c).into_iter().map(|(d, _)| d).collect() })
        })
        .collect();
    for m in machines::list().as_array().into_iter().flatten().filter(|m| m["state"] == "running") {
        if let (Some(name), Some(at)) = (m["name"].as_str(), m["ip"].as_str().and_then(|ip| ip.parse().ok())) {
            let domain = format!("{name}.{}", crate::dns::SUFFIX);
            hosts.push(Host { name: format!("machine {name}"), at, domains: vec![format!("*.{domain}"), domain] });
        }
    }
    // The same order each time, or a new one could take the address that an older one has always had.
    hosts.sort_by(|a, b| a.name.cmp(&b.name));
    hosts
}

/// Keeps the addresses up to date for as long as the VM runs.
pub async fn follow() {
    let Some(vm) = *NETWORK else { return };
    let (mut last, mut let_in) = (String::new(), false);
    let mut changes = state::changes();
    while changes.changed().await.is_ok() {
        tokio::time::sleep(PATIENCE).await;
        changes.borrow_and_update();
        let hosts = hosts();
        let given = {
            let mut given = GIVEN.lock().unwrap();
            give(vm, &mut given, &hosts.iter().map(|h| h.name.as_str()).collect::<Vec<_>>());
            given.clone()
        };
        let ways: Vec<(Ipv4Addr, Ipv4Addr)> = hosts.iter().filter_map(|h| Some((*given.get(&h.name)?, h.at))).collect();
        let rules = rules(vm, &ways);
        if rules != last {
            if !crate::ports::load("nft", &["-f", "-"], &rules).await {
                eprintln!("agent: containers have no addresses on the Mac");
                continue;
            }
            last = rules;
        }
        if !let_in && !ways.is_empty() {
            let_in = let_pass().await;
        }
        let mut domains = BTreeMap::new();
        // The first one with a domain has it in the proxy's table as well.
        for h in hosts.iter().rev() {
            if let Some(address) = given.get(&h.name) {
                domains.extend(h.domains.iter().map(|d| (d.to_lowercase(), *address)));
            }
        }
        // The Mac hears of a name once there's something at its address.
        if std::mem::replace(&mut *DOMAINS.lock().unwrap(), domains.clone()) != domains {
            state::changed();
        }
    }
}

/// Docker keeps everything out that isn't published, and this chain is where it lets others have a say. It makes the
/// chain at its first start and leaves alone what's in it. With its rules in nftables it goes by the mark (main.rs).
async fn let_pass() -> bool {
    let rule = format!("*filter\n-I DOCKER-USER -i eth0 -m mark --mark {MARK:#x} -j ACCEPT\nCOMMIT\n");
    crate::ports::load("iptables-restore", &["-w", "--noflush"], &rule).await || crate::settings::current().text.contains("nftables")
}

#[cfg(test)]
mod tests {
    use super::*;

    const VM: Ipv4Addr = Ipv4Addr::new(192, 168, 215, 2);

    #[test]
    fn a_container_keeps_its_address() {
        let mut given = BTreeMap::new();
        give(VM, &mut given, &["/db", "/web"]);
        let (db, web) = (given["/db"], given["/web"]);
        assert!(db != web && [db, web].iter().all(|a| a.octets()[..3] == [192, 168, 215] && a.octets()[3] >= FIRST));
        give(VM, &mut given, &["/web", "/zoo"]);
        assert_eq!((given.get("/db"), given["/web"]), (None, web));
        give(VM, &mut given, &["/db", "/web", "/zoo"]);
        assert_eq!(given["/db"], db, "made again, it has the same one");
    }

    #[test]
    fn everyone_has_another_one_until_there_are_none_left() {
        let names: Vec<String> = (0..300).map(|n| format!("/c{n}")).collect();
        let mut given = BTreeMap::new();
        give(VM, &mut given, &names.iter().map(String::as_str).collect::<Vec<_>>());
        let all: HashSet<_> = given.values().collect();
        assert_eq!((given.len(), all.len()), (251, 251));
        assert!(!all.contains(&at(VM, 1)) && !all.contains(&VM) && !all.contains(&at(VM, 255)));
    }

    #[test]
    fn the_rules_lead_to_containers() {
        let r = rules(VM, &[(at(VM, 9), Ipv4Addr::new(172, 17, 0, 2))]);
        assert!(r.contains("elements = { 192.168.215.9 : 172.17.0.2 }") && r.contains("ip saddr 192.168.215.1 ip daddr 192.168.215.0/24 ip daddr != 192.168.215.2 jump own"), "{r}");
        assert!(rules(VM, &[]).contains("map ways { type ipv4_addr : ipv4_addr;  }"));
    }
}
