// The docker command's own settings (~/.docker): its contexts, and which one it uses.
//
// The docker command drops whatever it doesn't know when it writes config.json. This changes one entry and leaves
// every other byte alone, so taking it out again gives back the same file.
use super::mac::Mac;
use serde_json::{json, Map, Value};
use std::ops::Range;
use std::path::PathBuf;

struct Entry {
    key: String,
    start: usize,
    value: Range<usize>,
}

fn after_string(b: &[u8], mut i: usize) -> usize {
    i += 1;
    while b[i] != b'"' {
        i += if b[i] == b'\\' { 2 } else { 1 };
    }
    i + 1
}

fn after_value(b: &[u8], mut i: usize) -> usize {
    let mut depth = 0;
    loop {
        match b[i] {
            b'"' => i = after_string(b, i) - 1,
            b'{' | b'[' => depth += 1,
            b'}' | b']' if depth > 0 => depth -= 1,
            c if depth == 0 && (c == b',' || c == b'}' || c.is_ascii_whitespace()) => return i,
            _ => {}
        }
        i += 1;
    }
}

/// Where the outermost object starts, what's in it, and where it ends. None if the text isn't a JSON object.
fn entries(text: &str) -> Option<(usize, Vec<Entry>, usize)> {
    // Only what's known to be right is scanned.
    serde_json::from_str::<Map<String, Value>>(text).ok()?;
    let b = text.as_bytes();
    let open = text.find('{')? + 1;
    let (mut i, mut out) = (open, Vec::new());
    loop {
        while b[i] == b',' || b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b[i] == b'}' {
            return Some((open, out, i));
        }
        let start = i;
        i = after_string(b, i);
        let key = serde_json::from_str(&text[start..i]).ok()?;
        while b[i] == b':' || b[i].is_ascii_whitespace() {
            i += 1;
        }
        let from = i;
        i = after_value(b, i);
        out.push(Entry { key, start, value: from..i });
    }
}

/// The text with this entry set to a value, or without it. None if the text isn't a JSON object.
fn with(text: &str, key: &str, value: Option<&Value>) -> Option<String> {
    let text = if text.trim().is_empty() { "{}" } else { text };
    let (open, all, close) = entries(text)?;
    // Of two with the same name, the last one counts.
    let at = all.iter().rposition(|e| e.key == key);
    let (place, new) = match (at, value) {
        (Some(i), Some(v)) => (all[i].value.clone(), v.to_string()),
        (None, Some(v)) => match all.last() {
            Some(last) => {
                let before = &text[..last.start];
                let space = &before[before.trim_end().len()..];
                (last.value.end..last.value.end, format!(",{space}{}: {v}", json!(key)))
            }
            None => (open..close, format!("\n\t{}: {v}\n", json!(key))),
        },
        (Some(0), None) => (if let Some(next) = all.get(1) { all[0].start..next.start } else { open..close }, String::new()),
        (Some(i), None) => (all[i - 1].value.end..all[i].value.end, String::new()),
        (None, None) => return Some(text.into()),
    };
    Some(format!("{}{new}{}", &text[..place.start], &text[place.end..]))
}

pub struct Docker<'a> {
    mac: &'a Mac,
    /// ~/.docker, unless the user has moved it.
    pub dir: PathBuf,
    /// The variable that wins over the current context in new terminal windows, and what it says.
    pub overruled: Option<(&'static str, String)>,
}

/// The file docker keeps a context in is named after this.
fn id(name: &str) -> String {
    extern "C" {
        // CommonCrypto, part of macOS's libSystem.
        fn CC_SHA256(data: *const u8, len: u32, out: *mut u8) -> *mut u8;
    }
    let mut hash = [0u8; 32];
    unsafe { CC_SHA256(name.as_ptr(), name.len() as u32, hash.as_mut_ptr()) };
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

impl Docker<'_> {
    pub fn new(mac: &Mac) -> Docker<'_> {
        let set = |k: &str| mac.environment().ok().and_then(|e| e.get(k)).filter(|v| !v.is_empty());
        let dir = set("DOCKER_CONFIG").map_or(PathBuf::from(&mac.home).join(".docker"), PathBuf::from);
        let overruled = ["DOCKER_HOST", "DOCKER_CONTEXT"].into_iter().find_map(|k| Some((k, set(k)?.clone())));
        Docker { mac, dir, overruled }
    }

    pub fn config_file(&self) -> PathBuf {
        self.dir.join("config.json")
    }

    fn text(&self) -> Result<String, String> {
        match std::fs::read_to_string(self.config_file()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{} can't be read: {}", self.config_file().display(), super::mac::reason(&e))),
            text => Ok(text.unwrap_or_default()),
        }
    }

    fn broken(&self) -> String {
        format!("{} isn't valid JSON, so Firdock leaves it alone. Correct it, then try again.", self.config_file().display())
    }

    pub fn config(&self) -> Result<Value, String> {
        let text = self.text()?;
        if text.trim().is_empty() {
            return Ok(json!({}));
        }
        serde_json::from_str(&text).ok().filter(Value::is_object).ok_or_else(|| self.broken())
    }

    fn set_config(&self, key: &str, value: Option<&Value>) -> Result<(), String> {
        let text = self.text()?;
        let new = with(&text, key, value).ok_or_else(|| self.broken())?;
        if new == text { Ok(()) } else { self.mac.write(&self.config_file(), &new, 0o600) }
    }

    /// The context the docker command uses when nothing else is said.
    pub fn current(&self) -> Result<Option<String>, String> {
        Ok(self.config()?["currentContext"].as_str().filter(|c| !c.is_empty()).map(String::from))
    }

    pub fn set_current(&self, name: Option<&str>) -> Result<(), String> {
        self.set_config("currentContext", name.map(Value::from).as_ref())
    }

    pub fn context_file(&self, name: &str) -> PathBuf {
        self.dir.join("contexts/meta").join(id(name)).join("meta.json")
    }

    fn context(&self, name: &str) -> Option<Value> {
        serde_json::from_slice(&std::fs::read(self.context_file(name)).ok()?).ok()
    }

    /// Where a context leads: "unix:///Users/me/.firdock/run/docker.sock".
    pub fn host(&self, name: &str) -> Option<String> {
        self.context(name)?["Endpoints"]["docker"]["Host"].as_str().map(String::from)
    }

    /// The same as `docker context create`, which not everyone has.
    pub fn context_text(name: &str, about: &str, host: &str) -> String {
        format!(r#"{{"Name":{},"Metadata":{{"Description":{}}},"Endpoints":{{"docker":{{"Host":{},"SkipTLSVerify":false}}}}}}"#, json!(name), json!(about), json!(host))
    }

    /// Its context outlives an app that was thrown away.
    fn app(&self, name: &str, file: &str, context: &str) -> Option<String> {
        let there = [self.mac.at("/Applications"), PathBuf::from(&self.mac.home).join("Applications")].iter().any(|d| d.join(format!("{file}.app")).exists());
        let listens = || self.host(context).and_then(|h| Some(std::path::Path::new(h.strip_prefix("unix://")?).exists()));
        (there || listens() == Some(true)).then(|| name.into())
    }

    /// Whom the docker command talks to with this context, in words. None if nobody would answer.
    pub fn whom(&self, context: Option<&str>) -> Option<String> {
        Some(match context {
            Some("orbstack") => self.app("OrbStack", "OrbStack", "orbstack")?,
            Some("desktop-linux") => self.app("Docker Desktop", "Docker", "desktop-linux")?,
            None | Some("default") => {
                let sock = self.mac.at("/var/run/docker.sock");
                let to = std::fs::read_link(&sock).unwrap_or(sock.clone()).display().to_string();
                match to {
                    _ if !sock.exists() => return None,
                    t if t.contains("/.orbstack/") => "OrbStack".into(),
                    t if t.contains("/.docker/") => "Docker Desktop".into(),
                    t => t,
                }
            }
            Some(name) => self.context(name)?["Metadata"]["Description"].as_str().filter(|d| !d.is_empty() && d.len() < 30).unwrap_or(name).into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::mac::tests::fake;

    #[test]
    fn one_entry_changes_and_comes_out_again() {
        let new = json!("firdock");
        let there_and_back = |text: &str| {
            let on = with(text, "currentContext", Some(&new)).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&on).unwrap()["currentContext"], "firdock", "{on}");
            assert_eq!(with(&on, "currentContext", None).unwrap(), text, "{on}");
            on
        };
        assert_eq!(there_and_back("{}\n"), "{\n\t\"currentContext\": \"firdock\"\n}\n");
        assert_eq!(there_and_back("{\n\t\"auths\": {},\n\t\"credsStore\": \"osx}\\\"keychain\"\n}"), "{\n\t\"auths\": {},\n\t\"credsStore\": \"osx}\\\"keychain\",\n\t\"currentContext\": \"firdock\"\n}");
        there_and_back(r#"{"a":[1,{"currentContext":"inner"}],"b":true}"#);
        there_and_back("{ \"a\" : 1 }");
        assert_eq!(with("", "a", Some(&json!(1))).unwrap(), "{\n\t\"a\": 1\n}");
    }

    #[test]
    fn a_context_is_put_back_where_it_was() {
        for text in [r#"{"currentContext":"kiri"}"#, "{\n  \"currentContext\" : \"kiri\" ,\n  \"x\": null\n}\n", "{\"x\":1e3,\"currentContext\":\"kiri\",\"y\":[]}"] {
            let on = with(text, "currentContext", Some(&json!("firdock"))).unwrap();
            assert_ne!(on, text);
            assert_eq!(with(&on, "currentContext", Some(&json!("kiri"))).unwrap(), text);
        }
        assert_eq!(with(r#"{"a":1,"b":2,"c":3}"#, "a", None).unwrap(), r#"{"b":2,"c":3}"#);
        assert_eq!(with(r#"{"a":1,"b":2,"c":3}"#, "c", None).unwrap(), r#"{"a":1,"b":2}"#);
        assert!(with("[1]", "a", None).is_none() && with("{\"a\":", "a", None).is_none() && with("{\"a\":1,}", "a", None).is_none());
    }

    #[test]
    fn contexts_are_the_same_as_dockers() {
        // From `docker context create firdock-dev --description "Firdock Dev" --docker "host=…"`, client 27.4.1.
        let theirs = r#"{"Name":"firdock-dev","Metadata":{"Description":"Firdock Dev"},"Endpoints":{"docker":{"Host":"unix:///tmp/x y/docker.sock","SkipTLSVerify":false}}}"#;
        assert_eq!(Docker::context_text("firdock-dev", "Firdock Dev", "unix:///tmp/x y/docker.sock"), theirs);
        assert_eq!(id("firdock-dev"), "60b02673fe0acdcfe5aa624dfc27cde9968bbb56417ac39e17dca4c918eddbb0");
    }

    #[test]
    fn it_says_who_answers() {
        let mac = fake("whom");
        std::fs::write(mac.at("/home/.zshenv"), "export DOCKER_HOST=tcp://1.2.3.4\n").unwrap();
        let d = Docker::new(&mac);
        assert_eq!((&d.overruled, d.current()), (&Some(("DOCKER_HOST", "tcp://1.2.3.4".into())), Ok(None)));
        assert_eq!(d.whom(None), None);
        std::fs::create_dir_all(d.context_file("colima").parent().unwrap()).unwrap();
        std::fs::write(d.context_file("colima"), Docker::context_text("colima", "", "unix:///c")).unwrap();
        assert_eq!((d.whom(Some("colima")).as_deref(), d.host("colima").as_deref()), (Some("colima"), Some("unix:///c")));
        assert_eq!((d.whom(Some("orbstack")), d.whom(Some("gone"))), (None, None));
        std::fs::create_dir_all(mac.at("/Applications/OrbStack.app")).unwrap();
        assert_eq!(d.whom(Some("orbstack")).as_deref(), Some("OrbStack"));
        std::fs::write(d.config_file(), "{ half").unwrap();
        assert!(d.set_current(Some("firdock")).unwrap_err().contains("isn't valid JSON"));
        assert_eq!(std::fs::read_to_string(d.config_file()).unwrap(), "{ half");
    }
}
