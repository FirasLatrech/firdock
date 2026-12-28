// Lets the Mac reach published ports on the VM's own network address, straight to the container. The
// kernel moves that traffic itself, about ten times faster than a relay over vsock.
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::net::Ipv4Addr;
use std::process::Stdio;
use std::sync::Mutex;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const CHAIN: &str = "FIRDOCK-PORTS";
// On the VM's address these belong to the domains proxy, so such a port gets another number here.
const RESERVED: [u16; 4] = [80, 443, crate::edge::HTTP_PORT, crate::edge::HTTPS_PORT];
const SPARE: std::ops::Range<u16> = 61000..65000;

/// Published port, and the port that reaches the same container on the VM's address.
pub type Direct = BTreeMap<u16, u16>;

static CURRENT: Mutex<(String, Direct)> = Mutex::new((String::new(), Direct::new()));
static ADDRESS: Mutex<Option<Ipv4Addr>> = Mutex::new(None);

fn plan(containers: &[&Value]) -> (String, Direct) {
    let mut targets = BTreeMap::new();
    for c in containers {
        let ip = c["NetworkSettings"]["Networks"]
            .as_object()
            .and_then(|n| n.values().find_map(|n| n["IPAddress"].as_str()?.parse::<Ipv4Addr>().ok()));
        let Some(ip) = ip else { continue };
        for p in c["Ports"].as_array().into_iter().flatten().filter(|p| p["Type"] == "tcp") {
            if let (Some(public), Some(private)) = (p["PublicPort"].as_u64(), p["PrivatePort"].as_u64()) {
                targets.insert(public as u16, (ip, private as u16));
            }
        }
    }
    let used: HashSet<u16> = targets.keys().copied().collect();
    let mut spare = SPARE.filter(|p| !used.contains(p));
    let mut rules = format!("*nat\n:{CHAIN} - [0:0]\n");
    let mut direct = Direct::new();
    for (public, (ip, private)) in targets {
        let Some(port) = (if RESERVED.contains(&public) { spare.next() } else { Some(public) }) else { continue };
        rules += &format!("-A {CHAIN} -p tcp --dport {port} -j DNAT --to-destination {ip}:{private}\n");
        direct.insert(public, port);
    }
    rules += &crate::gateway::rules(containers, crate::gateway::settings);
    (rules + "COMMIT\n", direct)
}

/// Loads firewall rules, all of them or none.
pub async fn load(program: &str, args: &[&str], rules: &str) -> bool {
    let load = async {
        let mut c = Command::new(program).args(args).stdin(Stdio::piped()).spawn().ok()?;
        c.stdin.take()?.write_all(rules.as_bytes()).await.ok()?;
        c.wait().await.ok().filter(|s| s.success())
    };
    load.await.is_some()
}

// What comes to the VM's address. Loading them again replaces what's in the chains.
fn doors(vm: Ipv4Addr, first: bool) -> String {
    let mac = crate::address::mac(vm);
    let ways = if first { format!(":{CHAIN} - [0:0]\n-I PREROUTING -j FIRDOCK-IN\n-A POSTROUTING -j FIRDOCK-OUT\n") } else { String::new() };
    // Published ports are for the Mac only, because other VMs share its virtual network. And the container
    // answers on the network it was reached through, whatever its default route is.
    format!(
        "*nat\n:FIRDOCK-IN - [0:0]\n:FIRDOCK-OUT - [0:0]\n{ways}\
         -A FIRDOCK-IN -s {mac} -d {vm} -p tcp -j {CHAIN}\n\
         -A FIRDOCK-OUT -s {mac} -m conntrack --ctstate DNAT -j MASQUERADE\nCOMMIT\n"
    )
}

// What stays ours when a container publishes the same port: domains on the VM's address (edge.rs) and the
// containers' DNS server. Docker can have its rules in iptables or in nftables, and this comes before both.
//
// Domains lead to what nobody has published, so from outside only the Mac may use them. Other VMs share its virtual
// network, and because macOS passes packets on, so can everyone else on the networks the Mac is in.
fn ours(vm: Ipv4Addr) -> String {
    let mac = crate::address::mac(vm);
    let (http, https, dns) = (crate::edge::HTTP_PORT, crate::edge::HTTPS_PORT, crate::DNS_ADDR);
    let server = dns.split(':').next().unwrap_or_default();
    let ask = format!("ip daddr {server} udp dport 53 dnat to {dns}; ip daddr {server} tcp dport 53 dnat to {dns}");
    format!(
        "table ip firdock-ours\ndelete table ip firdock-ours\ntable ip firdock-ours {{\n\
         chain arrives {{ type nat hook prerouting priority dstnat - 1; {ask}\n\
         ip daddr {vm} tcp dport 80 dnat to {vm}:{http}; ip daddr {vm} tcp dport 443 dnat to {vm}:{https}; }}\n\
         chain starts {{ type nat hook output priority dstnat - 1; {ask}; }}\n\
         chain enters {{ type filter hook input priority filter; iifname \"eth0\" ip saddr != {mac} tcp dport {{ {http}, {https} }} ct state new drop; }}\n}}\n"
    )
}

/// The address where they are.
pub fn address() -> Option<Ipv4Addr> {
    *ADDRESS.lock().unwrap()
}

async fn open_at(vm: Ipv4Addr, first: bool) {
    let (direct, ours) = (doors(vm, first), ours(vm));
    let (direct, ours) = tokio::join!(load("iptables-restore", &["-w", "--noflush"], &direct), load("nft", &["-f", "-"], &ours));
    if !(direct && ours) {
        eprintln!("agent: couldn't open the VM's address for domains, DNS and direct ports");
    }
    // The Mac may use it from now on.
    *ADDRESS.lock().unwrap() = Some(vm);
    crate::state::changed();
}

/// Opens them once the VM has an address, and again wherever it moves.
pub async fn open() {
    let mut address = crate::address::changes();
    let Ok(Some(vm)) = address.wait_for(Option::is_some).await.map(|vm| *vm) else { return };
    open_at(vm, true).await;
    tokio::spawn(async move {
        while address.changed().await.is_ok() {
            let vm = *address.borrow_and_update();
            if let Some(vm) = vm {
                open_at(vm, false).await;
            }
        }
    });
}

/// Points the chain at these containers. Says which ports the Mac may use this way: none if it failed.
pub async fn publish(containers: &[Value]) -> Direct {
    let (rules, direct) = plan(&containers.iter().collect::<Vec<_>>());
    if CURRENT.lock().unwrap().0 == rules {
        return direct;
    }
    let ok = load("iptables-restore", &["-w", "--noflush"], &rules).await;
    if !ok {
        eprintln!("agent: direct ports unavailable, using vsock");
    }
    let now = if ok { (rules, direct) } else { Default::default() };
    *CURRENT.lock().unwrap() = now.clone();
    now.1
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn from_outside_only_the_mac_may_use_domains() {
        let rules = ours(Ipv4Addr::new(192, 168, 64, 7));
        assert!(rules.contains("iifname \"eth0\" ip saddr != 192.168.64.1 tcp dport { 28080, 28443 } ct state new drop;"), "{rules}");
    }

    #[test]
    fn ports_lead_to_their_container() {
        let web = json!({
            "NetworkSettings": {"Networks": {"a": {"IPAddress": ""}, "b": {"IPAddress": "172.17.0.2"}}},
            "Ports": [{"PrivatePort": 80, "PublicPort": 8080, "Type": "tcp"}, {"PrivatePort": 80, "PublicPort": 80, "Type": "tcp"},
                      {"PrivatePort": 53, "PublicPort": 5353, "Type": "udp"}, {"PrivatePort": 9000, "Type": "tcp"}]
        });
        // Its port is the first spare one, so the web server's port 80 must get another.
        let other = json!({
            "NetworkSettings": {"Networks": {"a": {"IPAddress": "172.17.0.3"}}},
            "Ports": [{"PrivatePort": 1, "PublicPort": 61000, "Type": "tcp"}]
        });
        let host_network = json!({"NetworkSettings": {"Networks": {"host": {"IPAddress": ""}}}, "Ports": []});
        let (rules, direct) = plan(&[&web, &other, &host_network]);
        assert_eq!(direct, Direct::from([(80, 61001), (8080, 8080), (61000, 61000)]));
        assert!(rules.contains("--dport 61001 -j DNAT --to-destination 172.17.0.2:80\n"));
        assert!(rules.contains("--dport 8080 -j DNAT --to-destination 172.17.0.2:80\n"));
        assert!(rules.contains("--dport 61000 -j DNAT --to-destination 172.17.0.3:1\n"));
        assert_eq!(rules.matches("-A ").count(), 3);
    }
}
