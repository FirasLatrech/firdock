// What containers and machines use, read from the kernel's own counters when the app asks, and only then.
// Docker isn't asked: its `stats` takes a request of its own for every container.
//
// These are totals. The app makes rates of two answers, which is why each has a time.
use crate::{machines, state};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

const CGROUPS: &str = "/sys/fs/cgroup";

// A clock that never jumps, unlike the wall clock after the Mac has slept.
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

// The VM's disks, as `io.stat` calls them ("253:16"). Memory that is swapped goes to a device too, but stays memory.
static DISKS: LazyLock<Vec<String>> = LazyLock::new(|| {
    let all = std::fs::read_dir("/sys/block").into_iter().flatten().flatten();
    all.filter(|d| d.file_name().to_string_lossy().starts_with("vd")).filter_map(|d| Some(std::fs::read_to_string(d.path().join("dev")).ok()?.trim().to_string())).collect()
});

static MEMORY: LazyLock<Option<u64>> = LazyLock::new(|| Some(number(&std::fs::read_to_string("/proc/meminfo").ok()?, "MemTotal:")? * 1024));

/// Where a container's or a machine's counters are.
#[derive(Clone)]
struct Group {
    dir: String,
    /// The process whose network is all its own. Without one, its share can't be told apart.
    net: Option<String>,
    limit: Option<u64>,
}

impl Group {
    fn new(dir: String, net: Option<String>) -> Group {
        // "max" means there is no limit.
        let limit = std::fs::read_to_string(format!("{dir}/memory.max")).ok().and_then(|m| m.trim().parse().ok());
        Group { dir, net, limit }
    }

    fn container(id: &str, mode: &str) -> Group {
        let pid = state::init_pid(id);
        let dir = pid.as_ref().and_then(|p| own_group(&std::fs::read_to_string(format!("/proc/{p}/cgroup")).ok()?, id));
        let shared = mode == "host" || mode.starts_with("container:");
        Group::new(format!("{CGROUPS}{}", dir.unwrap_or_else(|| format!("/docker/{id}"))), pid.filter(|_| !shared))
    }

    fn machine(name: &str) -> Option<Group> {
        Some(Group::new(format!("{CGROUPS}/firdock-machines/{name}"), Some(machines::pid_of(name)?.to_string())))
    }

    /// None if it has just ended.
    fn read(&self) -> Option<Value> {
        let file = |name: &str| text(&format!("{}/{name}", self.dir));
        // Files that were read and can be read again don't count, as in `docker stats`.
        let files = number(&file("memory.stat")?, "inactive_file").unwrap_or(0);
        Some(json!({
            "cpu": number(&file("cpu.stat")?, "usage_usec")?,
            "memory": file("memory.current")?.trim().parse::<u64>().ok()?.saturating_sub(files),
            "limit": self.limit,
            "disk": disk(&file("io.stat")?, &DISKS),
            "net": self.net.as_ref().and_then(|pid| text(&format!("/proc/{pid}/net/dev"))).map(|t| net(&t)),
        }))
    }
}

// Finding out where they are takes as long as reading them, so that's only done after something has changed.
static CONTAINERS: Mutex<(u64, Vec<(String, Group)>)> = Mutex::new((0, Vec::new()));

fn containers() -> Vec<(String, Group)> {
    let (changes, running) = state::running();
    let mut known = CONTAINERS.lock().unwrap();
    if known.0 != changes {
        *known = (changes, running.into_iter().map(|(id, mode)| (id.clone(), Group::container(&id, &mode))).collect());
    }
    known.1.clone()
}

/// Reads a file of the kernel's with as few calls as possible: they claim to be empty, and the usual way
/// feels its way forward from there.
fn text(path: &str) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let (mut buf, mut len) = (vec![0u8; 8192], 0);
    loop {
        let n = f.read(&mut buf[len..]).ok()?;
        if n == 0 {
            break;
        }
        len += n;
        if len == buf.len() {
            buf.resize(len * 2, 0);
        }
    }
    buf.truncate(len);
    String::from_utf8(buf).ok()
}

/// The number that follows a word at the start of a line.
fn number(text: &str, word: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix(word)?.split_whitespace().next()?.parse().ok())
}

/// Bytes read from and written to these disks, from `io.stat`.
fn disk(text: &str, disks: &[String]) -> (u64, u64) {
    let lines = text.lines().filter_map(|l| l.split_once(' ')).filter(|(dev, _)| disks.iter().any(|d| d == dev));
    let sum = |key: &str| lines.clone().flat_map(|(_, l)| l.split(' ')).filter_map(|w| w.strip_prefix(key)?.parse::<u64>().ok()).sum();
    (sum("rbytes="), sum("wbytes="))
}

/// Bytes received and sent, from `/proc/PID/net/dev`. Only the ways in and out count: with Docker or
/// Kubernetes running inside, there are bridges too, and everything on them would count twice.
fn net(text: &str) -> (u64, u64) {
    let lines = text.lines().filter_map(|l| l.split_once(':')).filter(|(name, _)| name.trim().starts_with("eth"));
    let sum = |column: usize| lines.clone().filter_map(|(_, l)| l.split_whitespace().nth(column)?.parse::<u64>().ok()).sum();
    (sum(0), sum(8))
}

/// The control group Docker made for a container, from its first process: `0::/docker/ID/init.scope`. A
/// container with an init system of its own makes more inside it, and `--cgroup-parent` puts it elsewhere.
fn own_group(cgroup: &str, id: &str) -> Option<String> {
    let path = cgroup.trim().strip_prefix("0::")?;
    Some(path[..path.find(id)? + id.len()].to_string())
}

/// One JSON line. With the ID of a container or the name of a machine, only what that one uses.
pub fn read(one: Option<&str>) -> String {
    let at = START.elapsed().as_micros() as u64;
    let wanted = |name: &str| one.is_none_or(|o| o == name);
    let containers: HashMap<String, Value> = containers().into_iter().filter(|(id, _)| wanted(id)).filter_map(|(id, g)| Some((id, g.read()?))).collect();
    let machines: HashMap<String, Value> = machines::names().into_iter().filter(|n| wanted(n)).filter_map(|n| Some((n.clone(), Group::machine(&n)?.read()?))).collect();
    let mut v = json!({"at": at, "containers": containers, "machines": machines});
    if one.is_none() {
        let shared = |name: &str| Group { dir: format!("{CGROUPS}/{name}"), net: None, limit: None }.read();
        v["cpus"] = json!(std::thread::available_parallelism().map_or(1, |n| n.get()));
        v["memory"] = json!(*MEMORY);
        v["net"] = json!(text("/proc/self/net/dev").map(|t| net(&t)));
        v["engine"] = json!(shared("engine"));
        // All containers together, with those that have ended since and the steps of builds.
        v["docker"] = json!(shared("docker"));
    }
    v.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_as_the_kernel_writes_them() {
        let stat = "usage_usec 609035\nuser_usec 102609\nsystem_usec 506426\n";
        assert_eq!((number(stat, "usage_usec"), number(stat, "nr_periods")), (Some(609035), None));
        assert_eq!(number("inactive_anon 53248\ninactive_file 45056\n", "inactive_file"), Some(45056));
        assert_eq!(number("MemTotal:        8388608 kB\n", "MemTotal:"), Some(8388608));
        // Swap (252:0) without numbers, the data disk, and a loop device on it.
        let io = "252:0 \n253:16 rbytes=40960 wbytes=12 rios=2 wios=0 dbytes=0 dios=0\n7:0 rbytes=99 wbytes=99 rios=1 wios=1\n253:0 rbytes=1 wbytes=0\n";
        assert_eq!(disk(io, &["253:0".into(), "253:16".into()]), (40961, 12));
        assert_eq!(disk("", &["253:0".into()]), (0, 0));
    }

    #[test]
    fn only_the_way_in_and_out_counts_as_network() {
        let dev = "Inter-|   Receive                                                |  Transmit\n \
            face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    \
            lo:     500       5    0    0    0     0          0         0      500       5    0    0    0     0       0          0\n  \
            eth0: 1048576     700    0    0    0     0          0         0     2048      20    0    0    0     0       0          0\n  \
            eth1:      10       1    0    0    0     0          0         0       20       1    0    0    0     0       0          0\n\
            docker0:  777777    700    0    0    0     0          0         0   888888      20    0    0    0     0       0          0\n";
        assert_eq!(net(dev), (1048586, 2068));
    }

    #[test]
    fn a_containers_group_is_the_one_docker_made() {
        let id = "a".repeat(64);
        assert_eq!(own_group(&format!("0::/docker/{id}\n"), &id), Some(format!("/docker/{id}")));
        assert_eq!(own_group(&format!("0::/docker/{id}/init.scope\n"), &id), Some(format!("/docker/{id}")));
        assert_eq!(own_group(&format!("0::/mine/{id}\n"), &id), Some(format!("/mine/{id}")));
        assert_eq!(own_group("0::/\n", &id), None);
    }
}
