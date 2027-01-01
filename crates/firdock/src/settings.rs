// Firdock's lasting settings: config.json in its folder, which `firdock config` and the app write.
//
// Each can also be given for one start as a variable, FIRDOCK_MEMORY_GIB for memory_gib, and that one wins. A
// value that can't be right never keeps the VM from starting: the next best takes its place, and that's reported.
use serde_json::{json, Map, Value};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

const FILE: &str = "config.json";

enum Kind {
    /// The least and the most it may be, and what it is when nobody says.
    Number(u64, fn() -> u64, fn() -> u64),
    /// The first one is the default, and the one that's safe.
    Choice(&'static [&'static str]),
    Switch(bool),
    Network,
}

pub struct Setting {
    pub name: &'static str,
    pub about: &'static str,
    kind: Kind,
}

pub const ALL: [Setting; 8] = [
    Setting { name: "memory_gib", about: "The most memory the VM may take, in GiB", kind: Kind::Number(1, memory, || (memory() / 2).clamp(1, 8)) },
    Setting { name: "cpus", about: "How many processors it may use", kind: Kind::Number(1, processors, processors) },
    Setting { name: "idle_secs", about: "Idle seconds before sleep, 0 for never. By default 10 at 1 GiB or more, otherwise 90", kind: Kind::Number(0, || 604_800, || 90) },
    Setting { name: "disk_gib", about: "How big its disk may get, in GiB. It can be made bigger later, but not smaller", kind: Kind::Number(8, || 16_384, || 128) },
    Setting { name: "disk_sync", about: "full keeps every write through a power cut, fsync is faster and may lose the last ones", kind: Kind::Choice(&["full", "fsync"]) },
    Setting { name: "network", about: "The VM's network: auto for one of its own, addresses like 192.168.77.0 to choose them, or shared for the one of all VMs. An older macOS than 26 only has that one", kind: Kind::Network },
    Setting { name: "check_updates", about: "Whether the app looks for updates by itself", kind: Kind::Switch(true) },
    Setting { name: "stop_on_close", about: "Stop the VM and its containers when the last window closes or the app quits", kind: Kind::Switch(false) },
];

fn memory() -> u64 {
    let (mut bytes, mut len) = (0u64, std::mem::size_of::<u64>());
    unsafe { libc::sysctlbyname(c"hw.memsize".as_ptr(), (&raw mut bytes).cast(), &mut len, std::ptr::null_mut(), 0) };
    (bytes >> 30).max(1)
}

fn processors() -> u64 {
    std::thread::available_parallelism().map_or(4, |n| n.get() as u64)
}

pub fn find(name: &str) -> Option<&'static Setting> {
    ALL.iter().find(|s| s.name == name)
}

impl Setting {
    fn variable(&self) -> String {
        format!("FIRDOCK_{}", self.name.to_uppercase())
    }

    fn default(&self) -> Value {
        match self.kind {
            Kind::Number(_, _, default) => json!(default()),
            Kind::Choice(all) => json!(all[0]),
            Kind::Switch(default) => json!(default),
            Kind::Network => json!("auto"),
        }
    }

    pub fn allowed(&self) -> String {
        match self.kind {
            Kind::Number(least, most, _) => format!("a whole number from {least} to {}", most()),
            Kind::Choice(all) => all.join(" or "),
            Kind::Switch(_) => "on or off".into(),
            Kind::Network => "auto, shared, or a private network that ends in .0, like 192.168.77.0".into(),
        }
    }

    /// The value someone wrote, if it's one this setting can have.
    pub fn read(&self, text: &str) -> Option<Value> {
        let text = text.trim();
        self.check(&match self.kind {
            Kind::Number(..) => json!(text.parse::<u64>().ok()?),
            Kind::Choice(_) | Kind::Network => json!(text.trim_end_matches("/24")),
            Kind::Switch(_) => json!(match text {
                "on" | "true" | "yes" | "1" => true,
                "off" | "false" | "no" | "0" => false,
                _ => return None,
            }),
        })
    }

    fn check(&self, v: &Value) -> Option<Value> {
        let fine = match self.kind {
            Kind::Number(least, most, _) => v.as_u64().is_some_and(|n| (least..=most()).contains(&n)),
            Kind::Choice(all) => v.as_str().is_some_and(|c| all.contains(&c)),
            Kind::Switch(_) => v.is_boolean(),
            Kind::Network => v.as_str().is_some_and(|n| matches!(n, "auto" | "shared") || n.parse().is_ok_and(|n: Ipv4Addr| n.is_private() && n.octets()[3] == 0)),
        };
        fine.then(|| v.clone())
    }

    fn describe(&self) -> Value {
        let mut v = json!({"name": self.name, "about": self.about, "default": self.default(), "allowed": self.allowed()});
        match self.kind {
            Kind::Number(least, most, _) => (v["least"], v["most"]) = (json!(least), json!(most())),
            Kind::Choice(all) => v["choices"] = json!(all),
            Kind::Switch(_) | Kind::Network => {}
        }
        v
    }
}

/// A value as `firdock config` shows and takes it.
pub fn word(v: &Value) -> String {
    match v {
        Value::Bool(on) => (if *on { "on" } else { "off" }).into(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

#[derive(Clone)]
pub struct Settings {
    values: Map<String, Value>,
    /// Which of them come from where, if not from the defaults.
    sources: Map<String, Value>,
    pub problems: Vec<String>,
    /// Why macOS didn't start a VM with them.
    refused: Option<String>,
}

impl Settings {
    pub fn load(home: &str) -> Settings {
        Settings::from(std::fs::read_to_string(Path::new(home).join(FILE)).ok(), |v| std::env::var(v).ok())
    }

    fn from(file: Option<String>, variable: impl Fn(&str) -> Option<String>) -> Settings {
        let mut s = Settings { values: Map::new(), sources: Map::new(), problems: Vec::new(), refused: None };
        let file = match parse(file.as_deref().unwrap_or_default()) {
            Ok(f) => f,
            Err(e) => {
                s.problems.push(format!("{FILE} can't be read, so Firdock goes by its defaults. {e}"));
                Map::new()
            }
        };
        for k in file.keys().filter(|k| find(k).is_none()) {
            s.problems.push(format!("{FILE} has a setting {k}, which Firdock doesn't know."));
        }
        for x in &ALL {
            let mut value = x.default();
            if let Some(v) = file.get(x.name) {
                match x.check(v) {
                    Some(v) => {
                        value = v;
                        s.sources.insert(x.name.into(), FILE.into());
                    }
                    None => s.problems.push(format!("{} is {} in {FILE}, but it takes {}. Firdock goes by {}.", x.name, word(v), x.allowed(), word(&value))),
                }
            }
            if let Some(text) = variable(&x.variable()) {
                match x.read(&text) {
                    Some(v) => {
                        value = v;
                        s.sources.insert(x.name.into(), x.variable().into());
                    }
                    None => s.problems.push(format!("{} is '{text}', but it takes {}. Firdock goes by {}.", x.variable(), x.allowed(), word(&value))),
                }
            }
            s.values.insert(x.name.into(), value);
        }
        s
    }

    /// What Firdock runs with when it doesn't start with what it was told.
    pub fn fall_back(&mut self, why: &str) {
        let mut changed = Vec::new();
        for x in &ALL {
            if self.values.insert(x.name.into(), x.default()).is_some_and(|v| v != x.default()) {
                changed.push(x.name);
            }
        }
        self.sources.clear();
        self.refused = Some(format!("The VM doesn't start with your settings for {}, so it runs with the defaults. macOS says: {why}", changed.join(", ")));
    }

    pub fn is_default(&self) -> bool {
        ALL.iter().all(|x| self.values[x.name] == x.default())
    }

    pub fn number(&self, name: &str) -> u64 {
        self.values[name].as_u64().unwrap_or_default()
    }

    /// The number, if someone has set it.
    pub fn chosen(&self, name: &str) -> Option<u64> {
        self.sources.contains_key(name).then(|| self.number(name))
    }

    pub fn is(&self, name: &str, value: &str) -> bool {
        self.values[name] == value
    }

    /// The network that someone has chosen for the VM.
    pub fn chosen_network(&self) -> Option<Ipv4Addr> {
        self.values["network"].as_str()?.parse().ok()
    }

    pub fn get(&self, name: &str) -> &Value {
        &self.values[name]
    }

    /// What a VM was started with, so it can be told what a restart would change.
    pub fn of_vm(&self) -> Value {
        json!({"memory_gib": self.get("memory_gib"), "cpus": self.get("cpus"), "disk_sync": self.get("disk_sync"), "network": self.get("network"), "refused": self.refused})
    }

    pub fn list(&self) -> Value {
        ALL.iter()
            .map(|x| {
                let mut v = x.describe();
                (v["value"], v["source"]) = (self.values[x.name].clone(), self.sources.get(x.name).cloned().unwrap_or_default());
                v
            })
            .collect()
    }
}

fn parse(text: &str) -> Result<Map<String, Value>, String> {
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    crate::json_text::object(text).map_err(|e| e.to_string())
}

fn file(home: &str) -> PathBuf {
    Path::new(home).join(FILE)
}

/// Sets one setting, or takes it out with None. Whatever else is in the file stays.
pub fn save(home: &str, name: &str, value: Option<Value>) -> Result<(), String> {
    let file = file(home);
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let mut all = parse(&text).map_err(|e| format!("{} can't be read, so nothing was changed. {e}\nCorrect it, or go back to the defaults with: firdock config reset", file.display()))?;
    match value {
        Some(v) => all.insert(name.into(), v),
        None => all.remove(name),
    };
    let text = if all.is_empty() { None } else { Some(serde_json::to_string_pretty(&all).unwrap_or_default() + "\n") };
    write(&file, text)
}

pub fn reset(home: &str) -> Result<(), String> {
    write(&file(home), None)
}

/// Never leaves half a file: the daemon may be reading it.
fn write(file: &Path, text: Option<String>) -> Result<(), String> {
    let done = match text {
        Some(text) => {
            let new = file.with_extension(format!("new-{}", std::process::id()));
            std::fs::write(&new, text).and_then(|_| std::fs::rename(&new, file))
        }
        None if file.exists() => std::fs::remove_file(file),
        None => Ok(()),
    };
    done.map_err(|e| format!("{}: {e}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(file: &str, variables: &[(&str, &str)]) -> Settings {
        Settings::from(Some(file.into()), |n| variables.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string()))
    }

    #[test]
    fn a_variable_wins_over_the_file_and_that_over_the_default() {
        let s = with(r#"{"idle_secs": 600, "disk_sync": "fsync"}"#, &[("FIRDOCK_IDLE_SECS", "5")]);
        assert_eq!((s.number("idle_secs"), s.is("disk_sync", "fsync"), s.number("disk_gib")), (5, true, 128));
        assert!(s.problems.is_empty(), "{:?}", s.problems);
        let sources: Vec<_> = s.list().as_array().unwrap().iter().map(|x| x["source"].clone()).collect();
        assert_eq!(sources[2..5], [json!("FIRDOCK_IDLE_SECS"), Value::Null, json!("config.json")]);
        assert!(!s.is_default() && with("", &[]).is_default());
    }

    #[test]
    fn a_bad_value_falls_back_and_is_reported() {
        for bad in [r#"{"cpus": 0}"#, r#"{"cpus": 4096}"#, r#"{"cpus": "4"}"#, r#"{"cpus": -1}"#, r#"{"cpus": 1.5}"#, r#"{"cpus": null}"#] {
            let s = with(bad, &[]);
            assert_eq!((s.number("cpus"), s.problems.len()), (processors(), 1), "{bad}");
        }
        // A bad variable leaves what the file says.
        let s = with(r#"{"idle_secs": 600}"#, &[("FIRDOCK_IDLE_SECS", "soon"), ("FIRDOCK_DISK_SYNC", "off")]);
        assert_eq!((s.number("idle_secs"), s.is("disk_sync", "full"), s.problems.len()), (600, true, 2));
        for broken in ["{", "[]", "{\"cpus\": 4,}", "4", "\u{0}"] {
            let s = with(broken, &[]);
            assert!(s.is_default() && s.problems.len() == 1, "{broken}");
        }
        assert!(with(r#"{"memory": 4}"#, &[]).problems[0].contains("memory"));
    }

    #[test]
    fn when_macos_refuses_them_the_defaults_take_over() {
        let mut s = with(r#"{"cpus": 1, "idle_secs": 7}"#, &[]);
        s.fall_back("too many");
        let said = s.refused.clone().unwrap();
        assert!(s.is_default() && said.contains("idle_secs") && said.contains("cpus") && !said.contains("memory") && said.ends_with("too many"), "{said}");
    }

    #[test]
    fn saving_one_leaves_the_others() {
        let home = std::env::temp_dir().join(format!("firdock-settings-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let (home, file) = (home.display().to_string(), home.join(FILE));
        save(&home, "cpus", Some(json!(2))).unwrap();
        save(&home, "idle_secs", Some(json!(0))).unwrap();
        save(&home, "cpus", None).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\n  \"idle_secs\": 0\n}\n");
        std::fs::write(&file, "{ mine").unwrap();
        assert!(save(&home, "cpus", None).unwrap_err().contains("nothing was changed"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ mine");
        reset(&home).unwrap();
        reset(&home).unwrap();
        save(&home, "cpus", None).unwrap();
        assert!(!file.exists());
        std::fs::remove_dir(home).unwrap();
    }

    #[test]
    fn stop_on_close_requires_an_explicit_opt_in() {
        let enabled = |file: &str| Settings::from(Some(file.into()), |_| None).get("stop_on_close") == true;
        assert!(!enabled("{}"));
        assert!(!enabled(r#"{"stop_on_close":"yes"}"#));
        assert!(!enabled(r#"{"stop_on_close":false}"#));
        assert!(enabled(r#"{"stop_on_close":true}"#));
        assert_eq!(find("check_updates").unwrap().default(), true);
    }

    #[test]
    fn words_are_read_as_they_are_shown() {
        for x in &ALL {
            assert_eq!(x.read(&word(&x.default())), Some(x.default()), "{}", x.name);
        }
        assert_eq!(find("memory_gib").unwrap().read("6GB"), None);
        let network = |s: &str| find("network").unwrap().read(s);
        assert_eq!((network("10.7.0.0/24"), network("shared")), (Some(json!("10.7.0.0")), Some(json!("shared"))));
        assert!(["8.8.8.0", "192.168.1.1", "192.168.1", "mine", ""].iter().all(|n| network(n).is_none()));
        assert_eq!(find("check_updates").unwrap().read("off"), Some(json!(false)));
    }
}
