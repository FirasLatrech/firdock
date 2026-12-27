// Kubernetes: one k3s process in the VM, whose pods are run by Docker, so every image Docker has is there.
//
// It's off until someone starts it, and nothing of it is there until then. k3s only does what nothing here does
// already: the API, scheduling, and running pods. Names, volumes, load balancers and Ingress come from the agent,
// so an empty cluster has no pods. If nothing runs in it when the VM stops, it waits for someone to ask for it.
mod api;
mod docker;
mod services;
mod volumes;

pub use docker::changed as docker_changed;
pub use services::{hosts, route};

use crate::{down, late, state};
use api::Api;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc::UnboundedSender, watch, Mutex};

// To update: take the version of k3s's `stable` channel and the digest of its image, and run scripts/e2e-k8s.sh.
const VERSION: &str = "v1.37.4+k3s1";
const DIGEST: &str = "sha256:df13d70f3ae9f8b4fc60516ef6c78d6f7da7367e41016611ed9a7f2e9b804f9a";

const DIR: &str = "/data/k8s";
/// It's meant to run.
const ON: &str = "/data/k8s/on";
/// Nothing ran in it when the VM stopped.
const EMPTY: &str = "/data/k8s/empty";
const LOG: &str = "/data/k8s/k3s.log";
const KUBECONFIG: &str = "/run/firdock/kubeconfig";
const MAX_LOG: u64 = 10 * 1024 * 1024;
const NODE: &str = "firdock";
/// An address of its own, so it doesn't matter when the VM's changes. It's on the machines' bridge, because
/// Docker Swarm can't choose an address when lo has several.
const API: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(198, 19, 249, 3), 6443);
/// The agent answers DNS here for all containers.
const DNS: &str = "198.19.249.1";
const READY: Duration = Duration::from_secs(120);
/// Resolvers ask again after 5 seconds.
const NAMES: Duration = Duration::from_secs(4);
const POLL: Duration = Duration::from_millis(50);
const SLACK: Duration = Duration::from_millis(50);

type Res<T = ()> = Result<T, String>;

#[derive(Clone, Copy, Default, PartialEq)]
struct Cluster {
    /// Someone has started it, and not stopped it since.
    on: bool,
    /// It should be running now.
    wanted: bool,
    running: bool,
    ready: bool,
}

static CLUSTER: LazyLock<watch::Sender<Cluster>> = LazyLock::new(Default::default);
/// One start, stop or delete at a time.
static CHANGE: Mutex<()> = Mutex::const_new(());

fn set(f: impl FnOnce(&mut Cluster)) {
    CLUSTER.send_if_modified(|c| {
        let before = *c;
        f(c);
        *c != before
    });
    state::changed();
}

async fn until(what: impl FnMut(&Cluster) -> bool) -> Cluster {
    CLUSTER.subscribe().wait_for(what).await.map_or(Cluster::default(), |c| *c)
}

async fn sh(script: &str) -> Res<String> {
    let out = Command::new("sh").args(["-c", script]).stdin(Stdio::null()).output().await.map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(err.lines().last().unwrap_or("failed").to_string())
}

fn installed() -> Option<String> {
    fs::read_to_string(format!("{DIR}/bin/version")).ok()
}

// Takes the programs out of k3s's own image, which Docker checks against the digest. The image isn't kept.
async fn fetch() -> Res {
    crate::connect_docker(down::Client::new(true)).await?;
    let script = format!(
        r#"set -eo pipefail; mkdir -p {DIR}; cd {DIR}; rm -rf new; mkdir new
        docker() {{ curl -sS --unix-socket {sock} "$@"; }}
        pulled=$(docker -X POST 'http://d/images/create?fromImage=rancher/k3s&tag={DIGEST}')
        case "$pulled" in *'"error"'* | *'"message"'*) echo "$pulled" | sed -n 's/.*"\(message\|error\)":"\(.*\)".*/\2/p' | tail -1 >&2; exit 1;; esac
        id=$(docker -H 'Content-Type: application/json' -d '{{"Image":"rancher/k3s@{DIGEST}"}}' http://d/containers/create | sed 's/.*"Id":"\([0-9a-f]*\)".*/\1/')
        docker "http://d/containers/$id/archive?path=/bin" | tar -x -C new --strip-components=1 \
            bin/k3s bin/kubectl bin/cni bin/bridge bin/host-local bin/loopback bin/portmap bin/conntrack
        docker -X DELETE "http://d/containers/$id"; docker -X DELETE 'http://d/images/rancher/k3s@{DIGEST}' >/dev/null
        printf %s '{VERSION}' > new/version; sync -f new; rm -rf bin; mv new bin"#,
        sock = crate::DOCKER_SOCK
    );
    sh(&script).await.map(|_| ()).map_err(|e| format!("couldn't download Kubernetes: {e}"))
}

// Pods are on a bridge of their own. Its rules are here instead of being made again for each pod. Other VMs share
// the Mac's virtual network, and none of the cluster's addresses are for them.
const RULES: [&str; 3] = [
    "raw PREROUTING -i eth0 -d 198.19.249.3 -j DROP",
    "raw PREROUTING -i eth0 -d 10.42.0.0/15 -j DROP",
    "nat POSTROUTING -s 10.42.0.0/16 ! -o cni0 -j MASQUERADE",
];

fn network() -> Value {
    json!({"cniVersion": "1.0.0", "name": "firdock", "plugins": [
        {"type": "bridge", "bridge": "cni0", "isDefaultGateway": true, "forceAddress": true, "hairpinMode": true,
         "ipam": {"type": "host-local", "ranges": [[{"subnet": "10.42.0.0/24"}]], "dataDir": "/run/cni/networks"}},
        {"type": "portmap", "capabilities": {"portMappings": true}},
    ]})
}

fn kubelet() -> Value {
    json!({
        "apiVersion": "kubelet.config.k8s.io/v1beta1", "kind": "KubeletConfiguration",
        "address": API.ip(),
        "clusterDNS": [DNS],
        // The images are Docker's. The kubelet must never clean them up.
        "imageGCHighThresholdPercent": 100, "imageGCLowThresholdPercent": 99,
        "makeIPTablesUtilChains": false,
        // Each sign of life is written to the disk.
        "nodeLeaseDurationSeconds": 3600, "nodeStatusUpdateFrequency": "5m0s", "nodeStatusReportFrequency": "1h0m0s",
        // How much is in each volume, counted file by file every minute.
        "volumeStatsAggPeriod": "-1s",
    })
}

fn arguments() -> Vec<String> {
    let sock = docker::SOCK;
    let mut all: Vec<String> = [
        "server", "--docker", "--disable-cloud-controller", "--disable-helm-controller", "--disable-network-policy",
        "--flannel-backend=none", "--egress-selector-mode=disabled",
        "--disable=coredns,servicelb,traefik,local-storage,metrics-server,runtimes,gateway-api-crd",
    ]
    .map(String::from)
    .to_vec();
    all.extend([
        format!("--container-runtime-endpoint={sock}"),
        format!("--data-dir={DIR}/k3s"),
        format!("--write-kubeconfig={KUBECONFIG}"),
        format!("--node-name={NODE}"),
        format!("--node-ip={}", API.ip()),
        format!("--bind-address={}", API.ip()),
        format!("--https-listen-port={}", API.port()),
        // What has been confirmed is on the disk (late.rs).
        format!("--datastore-endpoint=sqlite://{DIR}/k3s/server/db/state.db?_journal_mode=WAL&_synchronous=FULL&_busy_timeout=30000&_txlock=immediate&_stmt_cache_size=20&cache=shared"),
        format!("--kubelet-arg=root-dir={DIR}/kubelet"),
    ]);
    // There's nobody to agree with on who leads.
    all.extend(["controller-manager", "scheduler"].map(|c| format!("--kube-{c}-arg=leader-elect=false")));
    // Numbers about its database, counted again and again for nobody. kine tidies it up itself.
    all.extend(["etcd-count-metric-poll-period=0", "etcd-db-metric-poll-interval=0", "etcd-compaction-interval=0"].map(|a| format!("--kube-apiserver-arg={a}")));
    // Every ten seconds it would write down that it's still the API server, and where (`furnish` says so once).
    all.extend(["endpoint-reconciler-type=none", "feature-gates=APIServerIdentity=false"].map(|a| format!("--kube-apiserver-arg={a}")));
    // With one node, nobody has to find out whether it's still there. After the Mac's sleep it would look dead.
    all.push("--kube-controller-manager-arg=node-monitor-grace-period=2h".into());
    all.push("--kube-proxy-arg=iptables-sync-period=1h".into());
    all.push(format!("--kube-proxy-arg=nodeport-addresses={}/32", API.ip()));
    all.push("--kube-proxy-arg=iptables-localhost-nodeports=false".into());
    all
}

async fn prepare() -> Res {
    let db = format!("{DIR}/k3s/server/db");
    let kubelet_d = format!("{DIR}/k3s/agent/etc/kubelet.conf.d");
    let show = |e: std::io::Error| e.to_string();
    for d in ["etc", "kubelet", "cni/net.d", "logs", "volumes"].map(|d| format!("{DIR}/{d}")).iter().chain([&db, &kubelet_d, &"/run/cni".into(), &"/var/log/pods".into()]) {
        fs::create_dir_all(d).map_err(|e| format!("{d}: {e}"))?;
    }
    late::journal_folder(&db).map_err(show)?;
    let _ = std::os::unix::fs::symlink("../bin", format!("{DIR}/cni/bin"));
    let _ = std::os::unix::fs::symlink("/sbin/firdock-agent", format!("{DIR}/bin/socat"));
    fs::write(format!("{DIR}/cni/net.d/10-firdock.conflist"), network().to_string()).map_err(show)?;
    fs::write(format!("{kubelet_d}/50-firdock.conf"), kubelet().to_string()).map_err(show)?;
    let rules = RULES.map(|r| r.split_once(' ').unwrap_or_default()).map(|(t, r)| format!("iptables -w -t {t} -C {r} 2>/dev/null || iptables -w -t {t} -A {r}")).join("\n");
    sh(&format!("mountpoint -q /var/log/pods || mount --bind {DIR}/logs /var/log/pods; ip addr replace {}/32 dev firdock0; {rules}", API.ip())).await.map(|_| ())
}

fn spawn() -> std::io::Result<Child> {
    let group = crate::control_group("k8s")?;
    if fs::metadata(LOG).is_ok_and(|m| m.len() > MAX_LOG) {
        fs::remove_file(LOG)?;
    }
    let log = fs::OpenOptions::new().append(true).create(true).open(LOG)?;
    let mut k3s = Command::new(format!("{DIR}/bin/k3s"));
    k3s.args(arguments()).current_dir(DIR).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    k3s.env("PATH", format!("/usr/sbin:/usr/bin:/sbin:/bin:{DIR}/bin")).env("GOGC", "50").env("GOMAXPROCS", "4");
    // Nobody renews certificates of a cluster that's only looked at now and then.
    k3s.env("CATTLE_NEW_SIGNED_CERT_EXPIRATION_DAYS", "3650");
    let fd = group.as_raw_fd();
    unsafe {
        k3s.pre_exec(move || {
            // Its many clocks may wait for each other. Idle, it wakes the VM a fifth as often, for half the CPU.
            libc::prctl(libc::PR_SET_TIMERSLACK, SLACK.as_nanos() as libc::c_ulong);
            crate::join_group(fd)
        })
    };
    k3s.spawn()
}

/// Whether pods can be made. In a new cluster that's a moment after the API answers.
async fn usable(api: &Api) -> bool {
    let is_ready = |node: Value| node["status"]["conditions"].as_array().is_some_and(|c| c.iter().any(|c| c["type"] == "Ready" && c["status"] == "True"));
    api.healthy().await
        && api.get(&format!("/api/v1/nodes/{NODE}")).await.is_some_and(is_ready)
        && api.get("/api/v1/namespaces/default/serviceaccounts/default").await.is_some()
}

// What other clusters come with, and manifests rely on: a class for volumes and one for Ingress, and DNS under its
// usual name.
async fn furnish(api: &Api) {
    let class = json!({
        "apiVersion": "networking.k8s.io/v1", "kind": "IngressClass", "spec": {"controller": "firdock.dev/ingress"},
        "metadata": {"name": services::CLASS, "annotations": {"ingressclass.kubernetes.io/is-default-class": "true"}},
    });
    let at = |service: &str, address: String, ports: Value| {
        json!({
            "apiVersion": "discovery.k8s.io/v1", "kind": "EndpointSlice", "addressType": "IPv4", "ports": ports,
            "metadata": {"name": service, "labels": {"kubernetes.io/service-name": service}},
            "endpoints": [{"addresses": [address], "conditions": {"ready": true}}],
        })
    };
    let api_at = at("kubernetes", API.ip().to_string(), json!([{"name": "https", "protocol": "TCP", "port": API.port()}]));
    let ports = json!([("dns", "UDP"), ("dns-tcp", "TCP")].map(|(name, proto)| json!({"name": name, "protocol": proto, "port": 53})));
    let dns = json!({
        "apiVersion": "v1", "kind": "Service", "metadata": {"name": "kube-dns", "labels": {"k8s-app": "kube-dns"}},
        "spec": {"clusterIP": "10.43.0.10", "ports": ports},
    });
    let dns_at = at("kube-dns", DNS.into(), ports);
    tokio::join!(
        api.create("/apis/storage.k8s.io/v1/storageclasses", volumes::class()),
        api.create("/apis/networking.k8s.io/v1/ingressclasses", class),
        api.create("/api/v1/namespaces/kube-system/services", dns),
        api.create("/apis/discovery.k8s.io/v1/namespaces/kube-system/endpointslices", dns_at),
        api.create("/apis/discovery.k8s.io/v1/namespaces/default/endpointslices", api_at),
    );
}

// Sees to everything k3s leaves to the agent, for as long as one k3s runs.
async fn attend() {
    let api = loop {
        if let Some(api) = Api::new() {
            if usable(&api).await {
                break api;
            }
        }
        tokio::time::sleep(POLL).await;
    };
    furnish(&api).await;
    let known = || {
        if services::complete() {
            set(|c| c.ready = true);
        }
        state::changed();
    };
    let announce = |group: &'static str, kind: &'static str| {
        let api = api.clone();
        move |all: &api::Objects| {
            for path in services::unannounced(kind, all) {
                let api = api.clone();
                tokio::spawn(async move { api.change(&format!("{group}/{path}"), &json!({"status": {"loadBalancer": {"ingress": [{"hostname": "localhost"}]}}})).await });
            }
        }
    };
    let (services_told, ingresses_told) = (announce("/api/v1", "services"), announce("/apis/networking.k8s.io/v1", "ingresses"));
    tokio::join!(
        api.follow("/api/v1/services", |all| {
            services::set_services(all);
            known();
            services_told(all);
        }),
        api.follow("/apis/discovery.k8s.io/v1/endpointslices", |all| {
            services::set_endpoints(all);
            known();
        }),
        api.follow("/apis/networking.k8s.io/v1/ingresses", |all| {
            services::set_ingresses(all);
            known();
            ingresses_told(all);
        }),
        api.follow("/api/v1/persistentvolumeclaims", |all| volumes::provide(&api, all)),
        api.follow("/api/v1/persistentvolumes", |all| volumes::remove(&api, all)),
    );
}

/// Finds out what was before the VM stopped. Comes before anyone can ask for it.
pub fn load() {
    let on = Path::new(ON).exists();
    set(|c| (c.on, c.wanted) = (on, on && !Path::new(EMPTY).exists()));
}

/// Runs k3s whenever it's wanted.
pub async fn run() {
    loop {
        until(|c| c.wanted).await;
        set(|c| c.running = true);
        if let Err(e) = crate::connect_docker(down::Client::new(true)).await {
            eprintln!("agent: Kubernetes needs Docker: {e}");
        }
        let _ = fs::remove_file(EMPTY);
        let front = tokio::spawn(docker::serve());
        if let Err(e) = prepare().await {
            eprintln!("agent: Kubernetes: {e}");
        }
        while CLUSTER.borrow().wanted {
            match spawn() {
                Ok(mut k3s) => {
                    let attending = tokio::spawn(attend());
                    tokio::select! {
                        r = k3s.wait() => eprintln!("agent: k3s exited ({r:?}), restarting. See {LOG}"),
                        // Its database is made for being cut off at any time, and asked nicely it takes 3 seconds.
                        _ = until(|c| !c.wanted) => drop(k3s.kill().await),
                    }
                    attending.abort();
                }
                Err(e) => eprintln!("agent: k3s: {e}"),
            }
            set(|c| c.ready = false);
            if CLUSTER.borrow().wanted {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        services::clear();
        front.abort();
        set(|c| c.running = false);
    }
}

async fn wait_ready() -> Res {
    match tokio::time::timeout(READY, until(|c| c.ready || !c.wanted)).await {
        Ok(c) if c.ready => Ok(()),
        Ok(_) => Err("it was stopped again".into()),
        Err(_) => {
            let log = fs::read_to_string(LOG).unwrap_or_default();
            let last = log.lines().rev().find(|l| l.contains("level=fatal") || l.contains("level=error")).or(log.lines().last()).unwrap_or("");
            Err(format!("Kubernetes didn't start. The last thing it said: {last}"))
        }
    }
}

pub async fn start(progress: UnboundedSender<String>) -> Res<Value> {
    let _one = CHANGE.lock().await;
    let old = installed();
    if old.as_deref() != Some(VERSION) {
        let _ = progress.send(format!("Downloading Kubernetes {VERSION} (85 MB)"));
        match (fetch().await, old) {
            (Ok(()), _) => {
                set(|c| c.wanted = false);
                until(|c| !c.running).await;
            }
            (Err(e), Some(old)) => drop(progress.send(format!("Staying with {old}: {e}"))),
            (Err(e), None) => return Err(e),
        }
    }
    fs::write(ON, "").map_err(|e| e.to_string())?;
    if !CLUSTER.borrow().ready {
        let _ = progress.send("Starting".into());
    }
    set(|c| (c.on, c.wanted) = (true, true));
    wait_ready().await?;
    let [ca, cert, key] = api::credentials().ok_or("Kubernetes has no certificates")?;
    Ok(json!({"version": installed(), "ca": ca, "cert": cert, "key": key}))
}

// What k3s and the pods leave behind in the VM.
const CLEAN: &str = r#"
for ipt in iptables ip6tables; do
    for t in nat filter mangle; do
        rules=$($ipt-save -t $t 2>/dev/null | awk '
            /^:(KUBE|CNI)-/ {c = substr($1, 2); chains = chains ":" c " - [0:0]\n"; gone = gone "-X " c "\n"}
            /^-A (KUBE|CNI)-/ {next}
            /^-A .* -j (KUBE|CNI)-/ {sub(/^-A/, "-D"); print}
            END {printf "%s%s", chains, gone}' | LC_ALL=C sort -s -k1.1,1.1r)
        [ -z "$rules" ] || printf '*%s\n%s\nCOMMIT\n' $t "$rules" | $ipt-restore -w --noflush
    done
done
ip link del cni0 2>/dev/null
rm -rf /run/cni/*
grep -o ' /data/k8s/kubelet/[^ ]*' /proc/mounts | sort -ru | while read -r m; do umount -l "$(printf '%b' "$m")"; done
umount /var/log/pods 2>/dev/null
true
"#;

pub async fn stop() -> Res {
    let _one = CHANGE.lock().await;
    halt_and_clean().await
}

async fn halt_and_clean() -> Res {
    let _ = fs::remove_file(ON);
    let was = *CLUSTER.borrow();
    set(|c| (c.on, c.wanted) = (false, false));
    until(|c| !c.running).await;
    if !was.on {
        return Ok(());
    }
    remove_pods().await;
    let undo = RULES.map(|r| r.split_once(' ').unwrap_or_default()).map(|(t, r)| format!("iptables -w -t {t} -D {r} 2>/dev/null")).join("\n");
    sh(&format!("{undo}\n{CLEAN}")).await.map(|_| ())
}

// Containers of pods, the finished ones too. Those that run get the usual ten seconds to end.
async fn remove_pods() {
    let filter = "%7B%22label%22%3A%5B%22io.kubernetes.pod.uid%22%5D%7D";
    let Some(Value::Array(all)) = state::docker_get(&format!("/containers/json?all=1&filters={filter}")).await else { return };
    let ids: Vec<String> = all.iter().filter_map(|c| c["Id"].as_str().map(String::from)).collect();
    let one = |id: String| async move {
        docker::ask("POST", &format!("/containers/{id}/stop?t=10")).await;
        docker::ask("DELETE", &format!("/containers/{id}?force=1&v=1")).await;
    };
    let tasks: Vec<_> = ids.into_iter().map(|id| tokio::spawn(one(id))).collect();
    for t in tasks {
        let _ = t.await;
    }
}

pub async fn delete() -> Res {
    let _one = CHANGE.lock().await;
    halt_and_clean().await?;
    sh(&format!("rm -rf {DIR}")).await.map(|_| ())
}

pub fn status() -> Value {
    let c = *CLUSTER.borrow();
    let memory = fs::read_to_string("/sys/fs/cgroup/k8s/memory.current").ok().and_then(|m| m.trim().parse::<u64>().ok()).filter(|_| c.running);
    let state = match c {
        Cluster { ready: true, .. } => "running",
        Cluster { wanted: true, .. } => "starting",
        Cluster { on: true, .. } => "asleep",
        _ => "off",
    };
    json!({"state": state, "version": installed(), "newer": installed().is_some_and(|v| v != VERSION).then_some(VERSION), "memory": memory, "pods": state::pods()})
}

/// What the Mac needs to know: whether it's on, and which ports to open.
pub fn summary<'a>(containers: impl Iterator<Item = &'a Value>) -> Value {
    let c = *CLUSTER.borrow();
    if !c.on {
        return Value::Null;
    }
    let mut ports: BTreeMap<String, Value> = BTreeMap::new();
    for p in containers.flat_map(services::host_ports).chain(services::on_mac()) {
        ports.insert(format!("{} {}", p["proto"], p["port"]), p);
    }
    json!({"ready": c.ready, "ports": ports.into_values().collect::<Vec<_>>()})
}

pub fn is_name(name: &str) -> bool {
    CLUSTER.borrow().on && services::is_name(name)
}

/// The answer to a DNS query for one of the cluster's names. While it starts, nothing is said not to exist.
pub async fn answer(q: &[u8], name: &str, end: usize, qtype: u16, tcp: bool) -> Option<Vec<u8>> {
    if !services::complete() {
        tokio::time::timeout(NAMES, until(|c| c.ready)).await.ok()?;
    }
    Some(services::answer(q, name, end, qtype, tcp))
}

/// Whether web requests for this host lead to the cluster.
pub fn serves(host: &str) -> bool {
    services::hosts_match(host)
}

/// The request for Docker's containers without those of pods, if there can be any.
pub fn without_pods(target: &str, what: &str) -> Option<String> {
    docker::without_pods(target, what).filter(|_| CLUSTER.borrow().on)
}

/// Whoever needs the cluster starts it, if it was left empty when the VM stopped.
pub async fn wake() -> Res {
    if !CLUSTER.borrow().on {
        return Err("there's no cluster running. Start it with: firdock k8s start".into());
    }
    set(|c| c.wanted = c.on);
    wait_ready().await
}

/// A connection to the API, once it's there.
pub async fn connect() -> Option<TcpStream> {
    wake().await.ok()?;
    TcpStream::connect(API).await.ok()
}

/// The kubectl that comes with k3s, for a request from the Mac. Mac folders have the same names in the VM.
pub fn kubectl(req: &Value) -> Command {
    let mut c = Command::new(format!("{DIR}/bin/kubectl"));
    let text = |k: &str| req[k].as_str().filter(|v| !v.is_empty());
    c.env_clear().env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin").env("TERM", text("term").unwrap_or("dumb"));
    c.env("KUBECONFIG", KUBECONFIG).env("KUBECACHEDIR", "/run/kubectl").current_dir(text("cwd").unwrap_or("/"));
    c.args(req["argv"].as_array().into_iter().flatten().filter_map(Value::as_str)).kill_on_drop(true);
    c
}

/// What the kubelet's side runs in a pod's network for `kubectl port-forward`, as `socat - TCP4:localhost:80`.
/// It's this program under another name.
pub fn socat(to: &str) -> std::io::Result<()> {
    use std::io::{copy, stdin};
    let port = to.rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let s = std::net::TcpStream::connect(("127.0.0.1", port)).or_else(|_| std::net::TcpStream::connect(("::1", port)))?;
    let (mut from, mut to) = (s.try_clone()?, s);
    std::thread::spawn(move || {
        let _ = copy(&mut stdin(), &mut to);
        let _ = to.shutdown(std::net::Shutdown::Write);
    });
    // Rust's own `stdout` would keep an unfinished line to itself.
    let mut out = unsafe { <fs::File as std::os::fd::FromRawFd>::from_raw_fd(1) };
    copy(&mut from, &mut out).map(|_| ())
}

/// Whether anything of someone's is in it that runs, or will run by itself. When in doubt it is.
pub async fn busy() -> bool {
    if !CLUSTER.borrow().running {
        return false;
    }
    let Some(api) = Api::new() else { return true };
    let some = |list: Option<Value>| list.is_none_or(|l| l["items"].as_array().is_none_or(|i| !i.is_empty()));
    some(api.get("/api/v1/pods?limit=1&fieldSelector=status.phase%21%3DSucceeded%2Cstatus.phase%21%3DFailed").await) || some(api.get("/apis/batch/v1/cronjobs?limit=1").await)
}

/// The VM stops. The cluster comes back with it, unless it's empty.
pub async fn halt() {
    if !CLUSTER.borrow().running {
        return;
    }
    if !busy().await {
        let _ = fs::write(EMPTY, "");
    }
    set(|c| c.wanted = false);
    until(|c| !c.running).await;
}
