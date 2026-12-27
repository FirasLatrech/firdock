//! What containers, machines and the VM itself use. The guest's agent and macOS count totals, and this makes
//! rates and short histories of them. One question answers for everything, where `docker stats` takes a
//! request for each container.
use crate::data;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// How often it's measured while the numbers are on screen.
pub const EVERY: Duration = Duration::from_secs(2);
/// A rate takes two readings, so the second one comes sooner.
pub const FIRST: Duration = Duration::from_millis(400);
/// How far back the graphs reach.
pub const SPAN: Duration = Duration::from_secs(120);
/// After a longer pause a rate would be an average over all of it, so it starts afresh.
const LAPSE: Duration = Duration::from_secs(6);
/// Less than this isn't worth a row: the counters are read one after the other, not at the same moment.
const NOISE: f32 = 1.;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Who {
    /// The whole VM, as macOS counts it.
    Vm,
    Container(String),
    Project(String),
    Machine(String),
    Engine,
    /// Steps of builds, and containers that ended before anyone could look.
    Brief,
    /// What's left of the VM: Linux itself, and the Mac's side of files, disk and network.
    Linux,
}

/// Counted since it started, apart from the memory.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Totals {
    /// Microseconds.
    pub cpu: u64,
    pub memory: u64,
    pub limit: Option<u64>,
    pub read: u64,
    pub written: u64,
    /// Received and sent. None when its share of a network can't be told apart.
    pub net: Option<(u64, u64)>,
}

/// What something uses at a moment.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Use {
    /// Percent of one core, as Activity Monitor counts.
    pub cpu: f32,
    pub memory: u64,
    /// Bytes per second.
    pub read: f32,
    pub written: f32,
    pub net: Option<(f32, f32)>,
}

impl Use {
    pub fn disk(&self) -> f32 {
        self.read + self.written
    }

    pub fn network(&self) -> f32 {
        self.net.map_or(0., |(r, s)| r + s)
    }

    fn between(then: &Totals, now: &Totals, micros: f32) -> Use {
        // A container that was started again counts from zero again.
        let rate = |a: u64, b: u64| b.checked_sub(a).unwrap_or(b) as f32 / micros.max(1.);
        Use {
            cpu: rate(then.cpu, now.cpu) * 100.,
            memory: now.memory,
            read: rate(then.read, now.read) * 1e6,
            written: rate(then.written, now.written) * 1e6,
            net: now.net.map(|n| {
                let t = then.net.unwrap_or_default();
                (rate(t.0, n.0) * 1e6, rate(t.1, n.1) * 1e6)
            }),
        }
    }

    fn add(&mut self, other: &Use) {
        self.cpu += other.cpu;
        self.memory += other.memory;
        self.read += other.read;
        self.written += other.written;
        if let Some((r, s)) = other.net {
            let mine = self.net.get_or_insert_default();
            mine.0 += r;
            mine.1 += s;
        }
    }
}

/// Every counter at one moment, or those of one container or machine.
#[derive(Debug)]
pub struct Reading {
    all: bool,
    /// By the VM's clock and by the Mac's.
    at: Duration,
    seen: Instant,
    cores: u32,
    memory: u64,
    groups: HashMap<Who, Totals>,
}

/// Why there is nothing to show.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Silence {
    /// Nothing is running, and so the VM is off.
    Asleep,
    Stopped,
    /// The engine is from before an update, and doesn't know the question until it's started again.
    Outdated,
}

/// Asks for what everything uses, or only one container (by ID) or machine. Neither wakes the VM nor keeps
/// it awake.
pub fn read(one: Option<&str>) -> Result<Reading, Silence> {
    let question = one.map_or("usage".to_string(), |o| format!("usage {o}"));
    let answer = data::ask(&question).and_then(|v| parse(&v));
    let state = if one.is_none() || answer.is_none() { data::overview() } else { None };
    let Some(mut reading) = answer else {
        return Err(match state {
            None => Silence::Stopped,
            // On its way up, it's as good as asleep: what can be measured will come.
            Some(s) if s.asleep || s.ip.is_empty() => Silence::Asleep,
            Some(_) => Silence::Outdated,
        });
    };
    if let Some(mac) = state.and_then(|s| s.vm_pid).and_then(of_process) {
        // macOS doesn't count a process's network, so that's what Linux saw going in and out.
        let net = reading.groups.get(&Who::Vm).and_then(|v| v.net);
        reading.groups.insert(Who::Vm, Totals { net, ..mac });
    }
    Ok(reading)
}

pub fn parse(v: &Value) -> Option<Reading> {
    let pair = |v: &Value| Some((v[0].as_u64()?, v[1].as_u64()?));
    let totals = |v: &Value| {
        let (read, written) = pair(&v["disk"]).unwrap_or_default();
        Some(Totals { cpu: v["cpu"].as_u64()?, memory: v["memory"].as_u64()?, limit: v["limit"].as_u64(), read, written, net: pair(&v["net"]) })
    };
    let mut groups = HashMap::new();
    for (kind, who) in [("containers", Who::Container as fn(String) -> Who), ("machines", Who::Machine)] {
        groups.extend(v[kind].as_object()?.iter().filter_map(|(k, t)| Some((who(k.clone()), totals(t)?))));
    }
    for (kind, who) in [("engine", Who::Engine), ("docker", Who::Brief)] {
        groups.extend(totals(&v[kind]).map(|t| (who, t)));
    }
    groups.extend(pair(&v["net"]).map(|net| (Who::Vm, Totals { net: Some(net), ..Default::default() })));
    let cores = v["cpus"].as_u64();
    Some(Reading { all: cores.is_some(), at: Duration::from_micros(v["at"].as_u64()?), seen: Instant::now(), cores: cores.unwrap_or(0) as u32, memory: v["memory"].as_u64().unwrap_or(0), groups })
}

extern "C" {
    // libSystem: what to multiply the kernel's ticks by, and then divide them by, to get nanoseconds.
    fn mach_timebase_info(info: *mut [u32; 2]) -> libc::c_int;
}

/// What macOS charges a process, as Activity Monitor shows it.
fn of_process(pid: i32) -> Option<Totals> {
    let info = data::rusage(pid)?;
    let mut base = [1, 1];
    unsafe { mach_timebase_info(&mut base) };
    let nanos = (info.ri_user_time + info.ri_system_time) as u128 * base[0] as u128 / base[1].max(1) as u128;
    Some(Totals { cpu: (nanos / 1000) as u64, memory: info.ri_phys_footprint, read: info.ri_diskio_bytesread, written: info.ri_diskio_byteswritten, ..Default::default() })
}

/// "3.4%", "120%".
pub fn fmt_cpu(cpu: f32) -> String {
    if cpu < 0.05 {
        "0%".into()
    } else if cpu < 9.95 {
        format!("{cpu:.1}%")
    } else {
        format!("{cpu:.0}%")
    }
}

/// "0 B/s", "1.2 MB/s".
pub fn fmt_rate(bytes: f32) -> String {
    data::fmt_bytes(bytes as u64) + "/s"
}

/// The last two minutes of one of them.
#[derive(Default)]
pub struct Line {
    pub points: VecDeque<(Duration, Use)>,
    pub limit: Option<u64>,
}

#[derive(Default)]
pub struct Meter {
    last: Option<Reading>,
    lines: HashMap<Who, Line>,
    /// The VM's cores and the most memory it can have.
    pub cores: u32,
    pub memory: u64,
}

impl Meter {
    pub fn line(&self, who: &Who) -> Option<&Line> {
        self.lines.get(who)
    }

    /// None until it was measured twice.
    pub fn now(&self, who: &Who) -> Option<Use> {
        self.lines.get(who)?.points.back().map(|p| p.1)
    }

    pub fn all(&self) -> impl Iterator<Item = &Who> {
        self.lines.keys()
    }

    /// The time of the newest point.
    pub fn at(&self) -> Duration {
        self.last.as_ref().map_or(Duration::ZERO, |l| l.at)
    }

    pub fn clear(&mut self) {
        *self = Meter::default();
    }

    /// Takes the next reading. `project` tells which Compose project a container belongs to.
    pub fn add(&mut self, now: Reading, project: impl Fn(&str) -> Option<String>) {
        if let Some(last) = self.last.take() {
            if now.at <= last.at {
                // The VM was started again, so nothing continues.
                self.lines.clear();
            } else if now.at - last.at < LAPSE && (last.all || !now.all) {
                self.compare(&last, &now, project);
            }
        }
        if now.all {
            (self.cores, self.memory) = (now.cores, now.memory);
        }
        self.last = Some(now);
    }

    fn compare(&mut self, last: &Reading, now: &Reading, project: impl Fn(&str) -> Option<String>) {
        let micros = (now.at - last.at).as_micros() as f32;
        let mut uses: HashMap<Who, Use> = HashMap::new();
        for (who, totals) in &now.groups {
            let micros = if *who == Who::Vm { now.seen.duration_since(last.seen).as_micros() as f32 } else { micros };
            let then = match last.groups.get(who) {
                Some(then) => *then,
                // It has started since. If it has used more than there was to use, it just couldn't be read before.
                None if last.all && totals.cpu as f32 <= micros * now.cores as f32 => Totals::default(),
                None => continue,
            };
            uses.insert(who.clone(), Use::between(&then, totals, micros));
        }
        if now.all {
            self.sum_up(&mut uses, project);
            self.lines.retain(|w, _| uses.contains_key(w));
        }
        for (who, u) in uses {
            let line = self.lines.entry(who.clone()).or_default();
            line.points.push_back((now.at, u));
            while line.points.front().is_some_and(|p| p.0 + SPAN < now.at) {
                line.points.pop_front();
            }
            line.limit = now.groups.get(&who).and_then(|g| g.limit);
        }
    }

    /// Adds the projects, and who has used the rest.
    fn sum_up(&self, uses: &mut HashMap<Who, Use>, project: impl Fn(&str) -> Option<String>) {
        let mut known = Use::default();
        let mut projects: HashMap<String, Use> = HashMap::new();
        for (who, u) in uses.iter() {
            if let Who::Container(id) = who {
                known.add(u);
                if let Some(p) = project(id) {
                    projects.entry(p).or_default().add(u);
                }
            }
        }
        if let Some(all) = uses.remove(&Who::Brief) {
            let cpu = all.cpu - known.cpu;
            // What it has read stays in memory without belonging to anyone, so only the rest is certain.
            if cpu > NOISE.max(known.cpu * 0.02) {
                uses.insert(Who::Brief, Use { cpu, ..Default::default() });
                known.cpu += cpu;
            }
        }
        for (who, u) in uses.iter() {
            if matches!(who, Who::Machine(_) | Who::Engine) {
                known.add(u);
            }
        }
        // Without macOS's side, there is only the network to tell.
        if let Some(vm) = uses.get(&Who::Vm).filter(|v| v.memory > 0) {
            uses.insert(Who::Linux, Use { cpu: (vm.cpu - known.cpu).max(0.), memory: vm.memory.saturating_sub(known.memory), ..Default::default() });
        } else {
            uses.remove(&Who::Vm);
        }
        uses.extend(projects.into_iter().map(|(p, u)| (Who::Project(p), u)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(secs: u64, containers: Value) -> Reading {
        parse(&json!({"at": secs * 1_000_000, "cpus": 4, "memory": 8_000_000_000u64, "net": [secs * 100, 0], "containers": containers, "machines": {"box": {"cpu": secs * 10_000, "memory": 7, "disk": [0, 0], "net": [0, 0]}}})).unwrap()
    }

    fn one(cpu: u64) -> Value {
        json!({"cpu": cpu, "memory": 50, "limit": 100, "disk": [cpu, 2 * cpu], "net": [cpu, 0]})
    }

    fn shop(id: &str) -> Option<String> {
        (id != "web").then(|| "shop".to_string())
    }

    #[test]
    fn two_readings_make_a_rate() {
        let mut m = Meter::default();
        m.add(at(10, json!({"web": one(5_000_000)})), shop);
        assert!(m.now(&Who::Container("web".into())).is_none(), "there is nothing to compare with yet");
        m.add(at(12, json!({"web": one(6_000_000)})), shop);
        let web = m.now(&Who::Container("web".into())).unwrap();
        assert_eq!((web.cpu, web.memory, web.read, web.written, web.net), (50., 50, 500_000., 1_000_000., Some((500_000., 0.))));
        assert_eq!(m.line(&Who::Container("web".into())).unwrap().limit, Some(100));
        assert_eq!(m.now(&Who::Machine("box".into())).unwrap().cpu, 1.);
        assert_eq!((m.cores, m.memory), (4, 8_000_000_000));
    }

    #[test]
    fn a_project_is_the_sum_of_its_containers() {
        let mut m = Meter::default();
        m.add(at(0, json!({"db": one(0), "api": one(0), "web": one(0)})), shop);
        m.add(at(1, json!({"db": one(100_000), "api": one(1_000_000), "web": one(500_000)})), shop);
        let all = m.now(&Who::Project("shop".into())).unwrap();
        assert_eq!((all.cpu.round(), all.memory), (110., 100));
        assert!(m.all().all(|w| *w != Who::Project("web".into())));
    }

    #[test]
    fn what_starts_ends_or_starts_again_makes_no_spike() {
        let mut m = Meter::default();
        let web = Who::Container("web".into());
        m.add(at(0, json!({"old": one(9_000_000)})), shop);
        // Started since, and half a second of work is possible in a second.
        m.add(at(1, json!({"web": one(500_000), "old": one(9_000_000)})), shop);
        assert_eq!(m.now(&web).unwrap().cpu, 50.);
        // Restarted: its counter is lower than before.
        m.add(at(2, json!({"web": one(200_000)})), shop);
        assert_eq!(m.now(&web).unwrap().cpu, 20.);
        assert!(m.line(&Who::Container("old".into())).is_none());
        // It couldn't be read for a moment. An hour of work can't have happened in a second.
        m.add(at(3, json!({})), shop);
        m.add(at(4, json!({"web": one(3_600_000_000)})), shop);
        assert!(m.now(&web).is_none());
        m.add(at(5, json!({"web": one(3_600_250_000)})), shop);
        assert_eq!(m.now(&web).unwrap().cpu, 25.);
        // Nobody looked for a while, and what happened meanwhile isn't what happens now.
        m.add(at(60, json!({"web": one(3_700_000_000)})), shop);
        assert_eq!(m.now(&web).unwrap().cpu, 25.);
        // The VM has started again, and with it the clock.
        m.add(at(1, json!({"web": one(1)})), shop);
        assert!(m.now(&web).is_none());
    }

    #[test]
    fn looking_at_one_container_keeps_the_others() {
        let mut m = Meter::default();
        let (web, db) = (Who::Container("web".into()), Who::Container("db".into()));
        let alone = |secs: u64, cpu: u64| parse(&json!({"at": secs * 1_000_000, "containers": {"web": one(cpu)}, "machines": {}})).unwrap();
        m.add(at(0, json!({"web": one(0), "db": one(100_000)})), shop);
        m.add(at(1, json!({"web": one(10_000), "db": one(200_000)})), shop);
        m.add(alone(2, 60_000), shop);
        assert_eq!((m.now(&web).unwrap().cpu, m.line(&db).unwrap().points.len(), m.cores), (5., 1, 4));
        // Back to all of them. What the others did meanwhile isn't known, and they haven't just started.
        m.add(at(3, json!({"web": one(80_000), "db": one(250_000)})), shop);
        assert_eq!((m.now(&web).unwrap().cpu, m.line(&db).unwrap().points.len()), (5., 1));
        m.add(at(4, json!({"web": one(90_000), "db": one(280_000)})), shop);
        assert_eq!((m.now(&web).unwrap().cpu, m.now(&db).unwrap().cpu, m.line(&db).unwrap().points.len()), (1., 3., 2));
    }

    #[test]
    fn the_past_is_forgotten_after_two_minutes() {
        let mut m = Meter::default();
        for s in 0..200 {
            m.add(at(s * 2, json!({"web": one(s)})), shop);
        }
        let points = &m.line(&Who::Container("web".into())).unwrap().points;
        assert_eq!((points.len(), points[0].0, points[60].0), (61, Duration::from_secs(278), Duration::from_secs(398)));
    }

    #[test]
    fn the_rest_is_what_nobody_else_used() {
        let with = |secs: u64, docker: u64, mac: u64| {
            let mut r = at(secs, json!({"web": one(secs * 1_000_000)}));
            r.seen = r.seen.checked_sub(Duration::from_secs(100)).unwrap() + Duration::from_secs(secs);
            r.groups.insert(Who::Brief, Totals { cpu: docker, ..Default::default() });
            r.groups.insert(Who::Engine, Totals { cpu: secs * 100_000, memory: 30, ..Default::default() });
            r.groups.insert(Who::Vm, Totals { cpu: mac, memory: 1000, ..Default::default() });
            r
        };
        let mut m = Meter::default();
        m.add(with(0, 0, 0), shop);
        // One second: the container 100%, a build 50%, the engine 10%, a machine 1%, and macOS counts 200%.
        m.add(with(1, 1_500_000, 2_000_000), shop);
        assert_eq!(m.now(&Who::Brief).unwrap().cpu.round(), 50.);
        let (linux, vm) = (m.now(&Who::Linux).unwrap(), m.now(&Who::Vm).unwrap());
        assert_eq!((linux.memory, vm.memory), (1000 - 50 - 30 - 7, 1000));
        assert!((linux.cpu - 39.).abs() < 0.5 && (vm.cpu - 200.).abs() < 0.5, "{linux:?} {vm:?}");
        // Nothing else ran in it, apart from what the clocks are off.
        m.add(with(2, 2_505_000, 3_000_000), shop);
        assert!(m.now(&Who::Brief).is_none());
    }
}
