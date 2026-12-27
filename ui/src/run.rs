//! Running an image: what the sheet describes, as Docker's JSON and as the `docker run` command that does the
//! same, and starting it. A missing image is pulled first.
use crate::docker::{self, enc, Body, Fault};
use crate::pull::{self, Reference};
use crate::work::{sentence, About, Done, Outcome, Problem, Report};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

/// The folders of the Mac that containers can see.
const SHARED: [&str; 4] = ["/Users", "/Volumes", "/private", "/tmp"];
/// Programs that end at once when nobody can type into them.
const SHELLS: [&str; 12] = ["sh", "bash", "ash", "zsh", "fish", "python", "python3", "node", "irb", "iex", "julia", "R"];

#[derive(Clone, Debug, PartialEq)]
pub struct Port {
    pub mac: u16,
    pub inside: u16,
    pub udp: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mount {
    /// A volume's name, or a path on the Mac.
    pub from: String,
    pub to: String,
    pub read_only: bool,
}

/// A container as the sheet describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spec {
    pub image: String,
    pub name: String,
    pub ports: Vec<Port>,
    pub env: Vec<(String, String)>,
    pub mounts: Vec<Mount>,
    /// "no", "unless-stopped", "always" or "on-failure".
    pub restart: &'static str,
    pub platform: Option<&'static str>,
    pub command: Vec<String>,
    /// Its program is a shell, so it needs a terminal to stay up.
    pub terminal: bool,
}

/// Quotes a word for a shell, only where it has to be.
pub fn quote(word: &str) -> String {
    if !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:=,@%+".contains(&b)) {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// A command with one group of words per line, as it's shown and copied.
pub fn as_text(groups: &[Vec<String>]) -> String {
    groups.iter().map(|g| g.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(" \\\n  ")
}

/// Splits what's typed the way a shell would. None when a quote is left open.
pub fn split(line: &str) -> Option<Vec<String>> {
    let (mut words, mut word, mut quote) = (Vec::new(), None::<String>, None);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => {
                let next = chars.next()?;
                let word = word.get_or_insert_default();
                if !matches!(next, '"' | '\\' | '$' | '`') {
                    word.push('\\');
                }
                word.push(next);
            }
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                word.get_or_insert_default();
                quote = Some(c);
            }
            (None, '\\') => word.get_or_insert_default().push(chars.next()?),
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

/// Whether a program needs someone typing to stay up.
pub fn is_shell(command: &[String]) -> bool {
    matches!(command, [one] if SHELLS.contains(&one.rsplit('/').next().unwrap_or(one)))
}

impl Spec {
    /// What `POST /containers/create` wants.
    pub fn body(&self) -> Value {
        let (mut bindings, mut exposed) = (Map::new(), Map::new());
        for p in &self.ports {
            let key = format!("{}/{}", p.inside, if p.udp { "udp" } else { "tcp" });
            exposed.insert(key.clone(), json!({}));
            let list = bindings.entry(key).or_insert_with(|| json!([]));
            if let Some(list) = list.as_array_mut() {
                list.push(json!({"HostPort": p.mac.to_string()}));
            }
        }
        let mut body = json!({
            "Image": self.image,
            "Env": self.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
            "ExposedPorts": exposed,
            "Tty": self.terminal,
            "OpenStdin": self.terminal,
            "HostConfig": {
                "PortBindings": bindings,
                "Binds": self.mounts.iter().map(Mount::text).collect::<Vec<_>>(),
                "RestartPolicy": {"Name": self.restart},
            },
        });
        if !self.command.is_empty() {
            body["Cmd"] = json!(self.command);
        }
        body
    }

    /// The command that does the same.
    pub fn docker_run(&self) -> Vec<Vec<String>> {
        let group = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        let mut out = vec![group(&["docker", "run", if self.terminal { "-dit" } else { "-d" }])];
        if !self.name.is_empty() {
            out.push(group(&["--name", &self.name]));
        }
        out.extend(self.ports.iter().map(|p| group(&["-p", &format!("{}:{}{}", p.mac, p.inside, if p.udp { "/udp" } else { "" })])));
        out.extend(self.env.iter().map(|(k, v)| group(&["-e", &format!("{k}={v}")])));
        out.extend(self.mounts.iter().map(|m| group(&["-v", &m.text()])));
        if self.restart != "no" {
            out.push(group(&["--restart", self.restart]));
        }
        if let Some(p) = self.platform {
            out.push(group(&["--platform", p]));
        }
        let mut last = vec![self.image.clone()];
        last.extend(self.command.iter().cloned());
        out.push(last);
        out
    }

    /// Creates and starts it, telling `report` about a pull.
    pub fn run(&self, report: &Report) -> Outcome {
        for m in self.mounts.iter().filter(|m| m.from.starts_with('/')) {
            if !std::path::Path::new(&m.from).exists() {
                return Err(Problem::new(format!("There's no {}", m.from), "Choose a folder or file that exists on this Mac."));
            }
        }
        let platform = self.platform.map(|p| format!("&platform={}", enc(p))).unwrap_or_default();
        let path = format!("/containers/create?name={}{platform}", enc(&self.name));
        let create = || docker::request("POST", &path, &[], Body::Json(&self.body()), &report.cancel).and_then(|r| r.rest());
        let made = match create() {
            Err(Fault::Refused { status: 404, .. }) => {
                let image = Reference::parse(&self.image).map_err(|why| Problem::new("That isn't an image name", why))?;
                pull::run(&image, self.platform, report)?;
                report.note(format!("Starting {}", self.name));
                create()
            }
            other => other,
        };
        let made: Value = serde_json::from_slice(&made.map_err(|f| self.explain(&f))?).unwrap_or_default();
        let id = made["Id"].as_str().unwrap_or(&self.name).to_string();
        if let Err(f) = docker::request("POST", &format!("/containers/{id}/start"), &[], Body::Nothing, &report.cancel) {
            // It never ran, so there's nothing in it. Its unnamed volumes were made with it a moment ago.
            let _ = docker::call("DELETE", &format!("/containers/{id}?force=1&v=1"), None);
            return Err(self.explain(&f));
        }
        let name = if self.name.is_empty() { &self.image } else { &self.name };
        Ok(Done { words: format!("Started {name}"), made: Some(About::Container(id)) })
    }

    fn explain(&self, fault: &Fault) -> Problem {
        let Fault::Refused { message, .. } = fault else { return fault.clone().into() };
        let m = message.to_lowercase();
        if m.contains("is already in use by container") {
            return Problem::new(format!("The name {} is taken", self.name), "Choose another name, or delete the container that has it.");
        }
        if m.contains("port is already allocated") || m.contains("address already in use") {
            let port = self.ports.iter().find(|p| m.contains(&format!(":{} ", p.mac)) || m.contains(&format!(":{}:", p.mac)));
            return Problem::new(port.map_or("A port is taken".into(), |p| format!("Port {} is taken", p.mac)), "Choose another one, or stop what uses it.");
        }
        if m.contains("executable file not found") || m.contains("no such file or directory: unknown") || m.contains("exec format error") {
            let program = self.command.first().map_or("its own command".to_string(), |c| format!("“{c}”"));
            return Problem::new(format!("The image can't run {program}"), if m.contains("exec format") { "It's made for another processor. Choose that one below." } else { "There's no such program in it. Check the command." });
        }
        Problem::new(format!("Couldn't start {}", self.name), sentence(message))
    }
}

impl Mount {
    fn text(&self) -> String {
        format!("{}:{}{}", self.from, self.to, if self.read_only { ":ro" } else { "" })
    }
}

/// Reads "80", "80/tcp" or "53/udp".
pub fn parse_inside(s: &str) -> Option<(u16, bool)> {
    let (port, kind) = s.trim().split_once('/').unwrap_or((s.trim(), "tcp"));
    let udp = match kind {
        "tcp" => false,
        "udp" => true,
        _ => return None,
    };
    port.parse().ok().filter(|p| *p > 0).map(|p| (p, udp))
}

/// What a source typed into the sheet stands for, or what's wrong with it.
pub fn parse_source(s: &str, home: &str) -> Result<String, &'static str> {
    let path = match s.strip_prefix('~') {
        Some("") => home.to_string(),
        Some(rest) if rest.starts_with('/') => format!("{home}{rest}"),
        _ => s.to_string(),
    };
    if path.starts_with('/') {
        let shared = SHARED.iter().any(|r| path.strip_prefix(r).is_some_and(|p| p.is_empty() || p.starts_with('/')));
        return if !shared {
            Err("Containers only see folders in /Users, /Volumes and /private.")
        } else if path.contains(':') {
            Err("Docker can't mount a path with a colon in it.")
        } else {
            Ok(path)
        };
    }
    if s.contains('/') || s.starts_with('.') {
        return Err("Write the folder's whole path, from / on.");
    }
    if valid_name(s) { Ok(path) } else { Err("A volume's name has only letters, digits, dots, dashes and underscores.") }
}

/// Docker's rule for the names of containers and volumes.
pub fn valid_name(s: &str) -> bool {
    s.len() > 1 && s.starts_with(|c: char| c.is_ascii_alphanumeric()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// `wanted`, or the first of `wanted-2`, `wanted-3`… that `taken` doesn't have.
pub fn free_name(wanted: &str, taken: &HashSet<String>) -> String {
    (1..).map(|n| if n == 1 { wanted.to_string() } else { format!("{wanted}-{n}") }).find(|n| !taken.contains(n)).unwrap_or_default()
}

/// The port to offer for one inside a container: the same if it's free, a familiar one for those below 1024.
pub fn suggest_port(inside: u16, free: impl Fn(u16) -> bool) -> Option<u16> {
    let first = match inside {
        443 => 8443,
        p if p < 1024 => 8000 + p,
        p => p,
    };
    (first..=u16::MAX).take(200).find(|p| free(*p))
}

/// Whether nothing on the Mac listens on a port. It only takes the port and never listens itself, because
/// that would make the Mac's firewall ask the user.
pub fn port_is_free(port: u16) -> bool {
    let v4 = |ip: std::net::Ipv4Addr| unsafe {
        let mut a: libc::sockaddr_in = std::mem::zeroed();
        a.sin_family = libc::AF_INET as u8;
        a.sin_port = port.to_be();
        a.sin_addr.s_addr = u32::from(ip).to_be();
        can_bind(libc::AF_INET, (&a as *const libc::sockaddr_in).cast(), std::mem::size_of_val(&a))
    };
    let v6 = |ip: std::net::Ipv6Addr| unsafe {
        let mut a: libc::sockaddr_in6 = std::mem::zeroed();
        a.sin6_family = libc::AF_INET6 as u8;
        a.sin6_port = port.to_be();
        a.sin6_addr.s6_addr = ip.octets();
        can_bind(libc::AF_INET6, (&a as *const libc::sockaddr_in6).cast(), std::mem::size_of_val(&a))
    };
    use std::net::{Ipv4Addr, Ipv6Addr};
    // A listener on every address and one on just this Mac don't get in each other's way, so ask for both.
    v4(Ipv4Addr::LOCALHOST) && v4(Ipv4Addr::UNSPECIFIED) && v6(Ipv6Addr::LOCALHOST) && v6(Ipv6Addr::UNSPECIFIED)
}

unsafe fn can_bind(family: libc::c_int, addr: *const libc::sockaddr, len: usize) -> bool {
    let s = libc::socket(family, libc::SOCK_STREAM, 0);
    if s < 0 {
        return true;
    }
    let on: libc::c_int = 1;
    // Without this, a port whose last connection just ended would look taken.
    libc::setsockopt(s, libc::SOL_SOCKET, libc::SO_REUSEADDR, (&on as *const libc::c_int).cast(), std::mem::size_of_val(&on) as u32);
    let taken = libc::bind(s, addr, len as u32) != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EADDRINUSE);
    libc::close(s);
    !taken
}

/// Variables without which an image stops right after it starts, and nothing in the image says so.
pub fn needed_env(image: &str) -> &'static [&'static str] {
    match crate::pull::Reference::parse(image).map(|r| r.path).unwrap_or_default().rsplit('/').next().unwrap_or("") {
        "postgres" | "postgis" | "timescaledb" | "pgvector" => &["POSTGRES_PASSWORD"],
        "mysql" => &["MYSQL_ROOT_PASSWORD"],
        "mariadb" => &["MARIADB_ROOT_PASSWORD"],
        _ => &[],
    }
}

/// What an image itself says about how it's run, to fill the sheet in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Defaults {
    pub ports: Vec<(u16, bool)>,
    pub volumes: Vec<String>,
    pub env: Vec<(String, String)>,
    /// The program and its arguments, as one line.
    pub command: String,
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
}

pub fn defaults(image: &Value) -> Defaults {
    let c = &image["Config"];
    let words = |v: &Value| v.as_array().into_iter().flatten().filter_map(|w| w.as_str().map(String::from)).collect::<Vec<_>>();
    let mut ports: Vec<(u16, bool)> = c["ExposedPorts"].as_object().into_iter().flatten().filter_map(|(k, _)| parse_inside(k)).collect();
    ports.sort();
    let (entrypoint, cmd) = (words(&c["Entrypoint"]), words(&c["Cmd"]));
    Defaults {
        ports,
        volumes: c["Volumes"].as_object().into_iter().flatten().map(|(k, _)| k.clone()).collect(),
        env: c["Env"].as_array().into_iter().flatten().filter_map(|e| e.as_str()?.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        command: cmd.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" "),
        entrypoint,
        cmd,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    #[test]
    fn splits_and_quotes_like_a_shell() {
        assert_eq!(split("nginx -g 'daemon off;'").unwrap(), ["nginx", "-g", "daemon off;"]);
        assert_eq!(split(r#"sh -c "echo \"a b\" \$X \n" c\ d '' "#).unwrap(), ["sh", "-c", r#"echo "a b" $X \n"#, "c d", ""]);
        assert_eq!(split("   ").unwrap(), Vec::<String>::new());
        assert_eq!((split("echo 'x"), split("a\\")), (None, None));
        assert_eq!((quote("a=b:1/2"), quote("a b"), quote("it's"), quote("")), ("a=b:1/2".into(), "'a b'".into(), "'it'\\''s'".into(), "''".into()));
        for hard in ["a", "", "a b", "it's", "$HOME", "a\"b", "back\\slash", "émoji 🐳", "*", "a;b", "line\nbreak"] {
            assert_eq!(split(&quote(hard)).unwrap(), [hard], "{hard:?}");
        }
    }

    #[test]
    fn the_command_and_the_request_say_the_same() {
        let s = Spec {
            image: "postgres:18".into(),
            name: "db".into(),
            ports: vec![Port { mac: 5433, inside: 5432, udp: false }, Port { mac: 53, inside: 53, udp: true }],
            env: vec![("POSTGRES_PASSWORD".into(), "a b".into())],
            mounts: vec![Mount { from: "db-data".into(), to: "/var/lib/postgresql".into(), read_only: false }, Mount { from: "/Users/me/x y".into(), to: "/x".into(), read_only: true }],
            restart: "unless-stopped",
            platform: Some("linux/amd64"),
            command: words("postgres -c fsync=off"),
            terminal: false,
        };
        assert_eq!(as_text(&s.docker_run()), "docker run -d \\\n  --name db \\\n  -p 5433:5432 \\\n  -p 53:53/udp \\\n  -e 'POSTGRES_PASSWORD=a b' \\\n  -v db-data:/var/lib/postgresql \\\n  -v '/Users/me/x y:/x:ro' \\\n  --restart unless-stopped \\\n  --platform linux/amd64 \\\n  postgres:18 postgres -c fsync=off");
        let b = s.body();
        assert_eq!(b["HostConfig"]["PortBindings"], json!({"5432/tcp": [{"HostPort": "5433"}], "53/udp": [{"HostPort": "53"}]}));
        assert_eq!(b["HostConfig"]["Binds"], json!(["db-data:/var/lib/postgresql", "/Users/me/x y:/x:ro"]));
        assert_eq!((b["Env"][0].as_str(), b["Cmd"][2].as_str(), b["Tty"].as_bool()), (Some("POSTGRES_PASSWORD=a b"), Some("fsync=off"), Some(false)));
        let plain = Spec { image: "alpine".into(), restart: "no", terminal: true, ..Default::default() };
        assert_eq!(as_text(&plain.docker_run()), "docker run -dit \\\n  alpine");
        assert!(plain.body()["Cmd"].is_null(), "the image's own command runs");
    }

    #[test]
    fn ports_names_and_sources() {
        assert_eq!((parse_inside("80"), parse_inside("53/udp"), parse_inside(" 80/tcp ")), (Some((80, false)), Some((53, true)), Some((80, false))));
        assert!(["", "0", "70000", "80/sctp", "x", "80/"].iter().all(|p| parse_inside(p).is_none()));
        assert_eq!(suggest_port(80, |_| true), Some(8080));
        assert_eq!(suggest_port(443, |_| true), Some(8443));
        assert_eq!(suggest_port(5432, |p| p > 5433), Some(5434));
        assert_eq!(suggest_port(65535, |_| false), None);
        let taken = HashSet::from(["web".to_string(), "web-2".to_string()]);
        assert_eq!((free_name("web", &taken), free_name("db", &taken)), ("web-3".into(), "db".into()));
        let source = |s: &str| parse_source(s, "/Users/me");
        assert_eq!((source("data"), source("~/code"), source("~"), source("/tmp/x")), (Ok("data".into()), Ok("/Users/me/code".into()), Ok("/Users/me".into()), Ok("/tmp/x".into())));
        assert!(["./x", "code/x", "/opt/x", "/Usersx", "a b", "", "x", "/Users/a:b"].iter().all(|s| source(s).is_err()));
    }

    #[test]
    fn a_port_in_use_is_seen() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(!port_is_free(port));
        drop(l);
        assert!(port_is_free(port));
    }

    #[test]
    fn an_image_fills_the_sheet_in() {
        let image = json!({"Config": {"ExposedPorts": {"443/tcp": {}, "80/tcp": {}}, "Volumes": {"/data": {}}, "Env": ["PATH=/bin", "A=b=c"], "Entrypoint": ["/entry.sh"], "Cmd": ["nginx", "-g", "daemon off;"]}});
        let d = defaults(&image);
        assert_eq!((d.ports, d.volumes, d.command.as_str()), (vec![(80, false), (443, false)], vec!["/data".to_string()], "nginx -g 'daemon off;'"));
        assert_eq!(d.env[1], ("A".into(), "b=c".into()));
        assert_eq!(defaults(&json!({"Config": {}})), Defaults::default());
        assert!(is_shell(&words("/bin/sh")) && is_shell(&words("python3")) && !is_shell(&words("sh -c x")) && !is_shell(&[]));
        assert_eq!((needed_env("postgres:18"), needed_env("bitnami/redis"), needed_env("ghcr.io/x/mysql")), (&["POSTGRES_PASSWORD"][..], &[][..], &["MYSQL_ROOT_PASSWORD"][..]));
    }

    #[test]
    fn a_refused_start_says_which_field() {
        let s = Spec { name: "web".into(), ports: vec![Port { mac: 80, inside: 1, udp: false }, Port { mac: 8080, inside: 80, udp: false }], command: words("nope"), ..Default::default() };
        let title = |m: &str| s.explain(&Fault::Refused { status: 500, message: m.into() }).title;
        assert_eq!(title("Conflict. The container name \"/web\" is already in use by container \"abc\"."), "The name web is taken");
        assert_eq!(title("failed to set up container networking: driver failed programming external connectivity on endpoint web (99e4): Bind for 127.0.0.1:8080 failed: port is already allocated"), "Port 8080 is taken");
        assert_eq!(title("failed to create task: exec: \"nope\": executable file not found in $PATH"), "The image can't run “nope”");
        assert_eq!(title("who knows"), "Couldn't start web");
    }
}
