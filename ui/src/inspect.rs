//! What Docker knows about a container, for three uses: the page that shows it, the `docker run` command that
//! would make it, and the request that makes it again from a newer image.
use crate::data;
use crate::logs::parse_rfc3339;
use serde_json::{json, Map, Value};

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Plain,
    /// A value that shouldn't be seen by whoever looks over someone's shoulder.
    Secret,
    Good,
    Bad,
    /// Words that explain the row above.
    Note,
    /// Leads to a volume, by its name.
    Volume(String),
    /// Leads to a folder or file of the Mac.
    Folder(String),
    /// Leads to a page in the browser.
    Link(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub name: String,
    pub value: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub title: &'static str,
    pub rows: Vec<Row>,
}

fn s<'a>(v: &'a Value) -> &'a str {
    v.as_str().unwrap_or("")
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
}

fn entries(v: &Value) -> impl Iterator<Item = (&String, &Value)> {
    v.as_object().into_iter().flatten()
}

/// "27 Dec 2026 · 3 minutes ago", or None for Docker's "never".
fn when(v: &Value) -> Option<String> {
    let secs = (parse_rfc3339(s(v))? / 1_000_000_000) as i64;
    (secs > 0).then(|| format!("{} · {}", data::fmt_date(secs as u64), data::fmt_ago(secs as u64)))
}

/// What a program wrote, without the colors.
fn without_colors(raw: &str) -> String {
    let mut ansi = crate::lines::Ansi::default();
    let line = |l: &str| {
        let mut text = String::new();
        ansi.read(l, &mut text, &mut Vec::new());
        text
    };
    raw.trim().lines().map(line).collect::<Vec<_>>().join("\n")
}

/// "4 s ago". Checks come so often that "just now" would be all there is.
fn short_ago(v: &Value) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let then = parse_rfc3339(s(v)).map(|n| (n / 1_000_000_000) as u64);
    then.map(|t| format!("{} ago", crate::work::duration(now.saturating_sub(t)))).unwrap_or_default()
}

/// What a program meant by the number it ended with.
pub fn exit_meaning(code: i64, out_of_memory: bool) -> String {
    if out_of_memory {
        return "It used more memory than it was allowed, so Linux ended it.".into();
    }
    match code {
        0 => "It finished without an error.".into(),
        1 => "It ended with an error. Its logs usually say which.".into(),
        2 => "It was started with something it doesn't understand, or ended with an error.".into(),
        125 => "Docker couldn't run it.".into(),
        126 => "Its command exists but can't be run.".into(),
        127 => "There's no such command in the image.".into(),
        130 => "It was interrupted, as with Ctrl+C.".into(),
        134 => "It gave up by itself after an error (abort).".into(),
        137 => "It was killed. Docker does that when it doesn't stop within its time.".into(),
        139 => "It crashed: it used memory that isn't its own.".into(),
        143 => "It was asked to stop, and did.".into(),
        c if (129..=192).contains(&c) => format!("It was ended by signal {}.", c - 128),
        _ => "It ended with an error of its own. Its logs usually say which.".into(),
    }
}

/// Whether a variable's name says that its value is nobody's business.
pub fn is_secret(name: &str) -> bool {
    let n = name.to_uppercase();
    ["PASSWORD", "PASSWD", "SECRET", "TOKEN", "PRIVATE_KEY", "API_KEY", "APIKEY", "ACCESS_KEY", "CREDENTIAL", "_PASS"].iter().any(|w| n.contains(w)) && !n.ends_with("_FILE")
}

/// "every 30 s", from Docker's nanoseconds.
fn every(v: &Value) -> Option<String> {
    let secs = v.as_f64()? / 1e9;
    (secs > 0.).then(|| if secs < 1. { format!("{:.0} ms", secs * 1000.) } else { crate::work::duration(secs.round() as u64) })
}

/// The ports a container gives to the Mac: the one there, the one inside, and whether it's TCP.
pub fn published(c: &Value) -> Vec<(u16, u16, bool)> {
    let mut all: Vec<(u16, u16, bool)> = entries(&c["NetworkSettings"]["Ports"])
        .flat_map(|(inside, list)| {
            let (port, kind) = inside.split_once('/').unwrap_or((inside, "tcp"));
            let (port, tcp) = (port.parse().unwrap_or(0), kind == "tcp");
            list.as_array().into_iter().flatten().filter_map(move |b| Some((s(&b["HostPort"]).parse().ok()?, port, tcp))).collect::<Vec<_>>()
        })
        .collect();
    all.sort();
    all.dedup();
    all
}

/// Everything the page shows, in the order people ask for it.
pub fn sections(c: &Value, domains: &[String], address: Option<&str>) -> Vec<Section> {
    let (state, config, host) = (&c["State"], &c["Config"], &c["HostConfig"]);
    let row = |name: &str, value: String, kind: Kind| Row { name: name.into(), value, kind };
    let plain = |name: &str, value: String| Row { name: name.into(), value, kind: Kind::Plain };
    let mut out = Vec::new();

    let mut rows = Vec::new();
    let status = s(&state["Status"]);
    let running = state["Running"] == true;
    let health = &state["Health"];
    rows.push(match status {
        "running" => row("Status", "Running".into(), Kind::Good),
        "paused" => plain("Status", "Paused".into()),
        "restarting" => row("Status", "Restarting, because it keeps ending".into(), Kind::Bad),
        "created" => plain("Status", "Never started".into()),
        "exited" => plain("Status", "Stopped".into()),
        other => plain("Status", other.to_string()),
    });
    if let Some(t) = when(&state["StartedAt"]) {
        rows.push(plain("Started", t));
    }
    if !running && status != "created" {
        rows.extend(when(&state["FinishedAt"]).map(|t| plain("Ended", t)));
        let code = state["ExitCode"].as_i64().unwrap_or(0);
        rows.push(row("Exit code", code.to_string(), if code == 0 || code == 143 { Kind::Plain } else { Kind::Bad }));
        rows.push(row("", exit_meaning(code, state["OOMKilled"] == true), Kind::Note));
    }
    if !s(&state["Error"]).is_empty() {
        rows.push(row("Docker says", s(&state["Error"]).into(), Kind::Bad));
    }
    let policy = &host["RestartPolicy"];
    let restarts = c["RestartCount"].as_u64().unwrap_or(0);
    let again = match s(&policy["Name"]) {
        "always" => "Always".to_string(),
        "unless-stopped" => "Unless it was stopped on purpose".into(),
        "on-failure" => match policy["MaximumRetryCount"].as_u64().unwrap_or(0) {
            0 => "After a failure".into(),
            n => format!("After a failure, up to {n} times"),
        },
        _ => "No".into(),
    };
    rows.push(plain("Starts again", again));
    if restarts > 0 {
        rows.push(row("Restarted", format!("{restarts} time{}", if restarts == 1 { "" } else { "s" }), Kind::Bad));
    }
    rows.push(plain("Image", s(&config["Image"]).into()));
    let command: Vec<String> = strs(&config["Entrypoint"]).into_iter().chain(strs(&config["Cmd"])).collect();
    if !command.is_empty() {
        rows.push(plain("Command", command.iter().map(|w| crate::run::quote(w)).collect::<Vec<_>>().join(" ")));
    }
    for (name, v) in [("Works in", &config["WorkingDir"]), ("Runs as", &config["User"])] {
        if !s(v).is_empty() {
            rows.push(plain(name, s(v).into()));
        }
    }
    out.push(Section { title: "Now", rows });

    if health["Status"].is_string() {
        let mut rows = Vec::new();
        let streak = health["FailingStreak"].as_u64().unwrap_or(0);
        rows.push(match s(&health["Status"]) {
            "healthy" => row("Health", "Healthy".into(), Kind::Good),
            "starting" => plain("Health", "Starting, not checked yet".into()),
            _ if streak < 2 => row("Health", "Unhealthy: the last check failed".into(), Kind::Bad),
            _ => row("Health", format!("Unhealthy: the last {streak} checks failed"), Kind::Bad),
        });
        let check = &config["Healthcheck"];
        let test = strs(&check["Test"]);
        let words = match test.first().map(String::as_str) {
            Some("CMD-SHELL") => test[1..].join(" "),
            Some("CMD") => test[1..].iter().map(|w| crate::run::quote(w)).collect::<Vec<_>>().join(" "),
            _ => test.join(" "),
        };
        rows.push(plain("Check", words));
        rows.push(plain("Every", every(&check["Interval"]).unwrap_or("30 s".into())));
        for l in health["Log"].as_array().into_iter().flatten().rev().take(5) {
            let code = l["ExitCode"].as_i64().unwrap_or(0);
            let said = without_colors(s(&l["Output"]));
            rows.push(row(&short_ago(&l["Start"]), if said.is_empty() { format!("Exit code {code}, without a word") } else { said }, if code == 0 { Kind::Good } else { Kind::Bad }));
        }
        out.push(Section { title: "Health", rows });
    }

    let mut rows: Vec<Row> = Vec::new();
    for (mac, inside, tcp) in published(c) {
        let kind = if tcp { Kind::Link(format!("http://localhost:{mac}")) } else { Kind::Plain };
        rows.push(row(&format!("localhost:{mac}"), format!("Port {inside}{} in the container", if tcp { "" } else { " (UDP)" }), kind));
    }
    rows.extend(address.map(|a| row(a, "Its own address on this Mac".into(), Kind::Plain)));
    rows.extend(domains.iter().map(|d| row(d, "Its own domain".into(), Kind::Link(format!("https://{d}")))));
    if !rows.is_empty() {
        out.push(Section { title: "Addresses", rows });
    }

    let mut rows: Vec<Row> = strs(&config["Env"]).iter().map(|e| e.split_once('=').unwrap_or((e, ""))).map(|(k, v)| row(k, v.into(), if is_secret(k) && !v.is_empty() { Kind::Secret } else { Kind::Plain })).collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    if !rows.is_empty() {
        out.push(Section { title: "Variables", rows });
    }

    let mut rows: Vec<Row> = Vec::new();
    for m in c["Mounts"].as_array().into_iter().flatten() {
        let only = if m["RW"] == false { ", read only" } else { "" };
        let (value, kind) = match s(&m["Type"]) {
            "volume" => {
                let name = s(&m["Name"]);
                let shown = if data::is_anonymous(name) { format!("Volume without a name ({}…)", &name[..12]) } else { format!("Volume {name}") };
                (shown, Kind::Volume(name.into()))
            }
            "bind" => (s(&m["Source"]).to_string(), Kind::Folder(s(&m["Source"]).into())),
            other => (other.to_string(), Kind::Plain),
        };
        rows.push(row(s(&m["Destination"]), format!("{value}{only}"), kind));
    }
    rows.extend(entries(&host["Tmpfs"]).map(|(path, _)| plain(path, "In memory".into())));
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    if !rows.is_empty() {
        out.push(Section { title: "Volumes and folders", rows });
    }

    let mut rows: Vec<Row> = Vec::new();
    for (name, n) in entries(&c["NetworkSettings"]["Networks"]) {
        let ip = s(&n["IPAddress"]);
        rows.push(plain(name, if ip.is_empty() { "Not connected now".into() } else { ip.into() }));
        let names: Vec<String> = strs(&n["DNSNames"]).into_iter().filter(|a| !s(&c["Id"]).starts_with(a.as_str())).collect();
        if !names.is_empty() {
            rows.push(row("", format!("Other containers there find it as {}", names.join(", ")), Kind::Note));
        }
    }
    match s(&host["NetworkMode"]) {
        "host" => rows = vec![plain("Network", "The VM's own".into())],
        "none" => rows = vec![plain("Network", "None".into())],
        m if m.starts_with("container:") => rows.push(plain("Network", "Another container's".into())),
        _ => {}
    }
    if !rows.is_empty() {
        out.push(Section { title: "Networks", rows });
    }

    let mut rows: Vec<Row> = Vec::new();
    let memory = host["Memory"].as_u64().unwrap_or(0);
    let cpus = host["NanoCpus"].as_f64().unwrap_or(0.) / 1e9;
    if memory > 0 {
        rows.push(plain("Memory", format!("At most {}", data::fmt_bytes(memory))));
    }
    if cpus > 0. {
        rows.push(plain("Processor", format!("At most {cpus} core{}", if cpus == 1. { "" } else { "s" })));
    }
    if host["Privileged"] == true {
        rows.push(row("Privileged", "It may do anything in the VM".into(), Kind::Bad));
    }
    let caps = strs(&host["CapAdd"]);
    if !caps.is_empty() {
        rows.push(plain("Extra rights", caps.join(", ")));
    }
    if !rows.is_empty() {
        out.push(Section { title: "Limits and rights", rows });
    }

    let rows: Vec<Row> = entries(&config["Labels"]).map(|(k, v)| plain(k, s(v).into())).collect();
    if !rows.is_empty() {
        out.push(Section { title: "Labels", rows });
    }

    let mut rows = vec![plain("Name", s(&c["Name"]).trim_start_matches('/').into()), plain("ID", s(&c["Id"]).into()), plain("Image ID", s(&c["Image"]).into())];
    rows.extend(when(&c["Created"]).map(|t| plain("Created", t)));
    out.push(Section { title: "Identity", rows });
    out
}

/// Only the rows with these words in them, and only the sections that have any.
pub fn search(all: &[Section], words: &str) -> Vec<Section> {
    let words = words.trim().to_lowercase();
    if words.is_empty() {
        return all.to_vec();
    }
    let hit = |r: &Row| r.name.to_lowercase().contains(&words) || r.kind != Kind::Secret && r.value.to_lowercase().contains(&words);
    all.iter()
        .filter_map(|s| {
            // Looking for "network" should bring the networks, whatever they're called.
            let rows: Vec<Row> = if s.title.to_lowercase().contains(&words) { s.rows.clone() } else { s.rows.iter().filter(|r| hit(r)).cloned().collect() };
            (!rows.is_empty()).then_some(Section { title: s.title, rows })
        })
        .collect()
}

/// Docker's list of settings that aren't the image's own.
fn own_list(mine: &Value, image: &Value) -> Vec<String> {
    let theirs = strs(image);
    strs(mine).into_iter().filter(|e| !theirs.contains(e)).collect()
}

/// The same for settings with names.
fn own_map(mine: &Value, image: &Value) -> Map<String, Value> {
    entries(mine).filter(|(k, v)| image[k.as_str()] != **v).map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// A number of bytes as `docker run` takes it: "512m".
fn short_bytes(n: u64) -> String {
    match n {
        n if n % (1 << 30) == 0 => format!("{}g", n >> 30),
        n if n % (1 << 20) == 0 => format!("{}m", n >> 20),
        n => n.to_string(),
    }
}

/// A time as `docker run` takes it, from Docker's nanoseconds.
fn short_time(n: u64) -> String {
    if n % 1_000_000_000 == 0 { format!("{}s", n / 1_000_000_000) } else { format!("{}ms", n / 1_000_000) }
}

fn is_compose(label: &str) -> bool {
    label.starts_with("com.docker.compose.") || label.starts_with("desktop.docker.io/")
}

/// The `docker run` command that would make this container. `image` is what the image says itself, which
/// needn't be repeated.
pub fn docker_run(c: &Value, image: &Value) -> Vec<Vec<String>> {
    let (config, host, own) = (&c["Config"], &c["HostConfig"], &image["Config"]);
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut add = |words: &[&str]| out.push(words.iter().map(|w| w.to_string()).collect());
    add(&["docker", "run", match (config["Tty"] == true, config["OpenStdin"] == true) {
        (true, true) => "-dit",
        (true, false) => "-dt",
        (false, true) => "-di",
        (false, false) => "-d",
    }]);
    if host["AutoRemove"] == true {
        add(&["--rm"]);
    }
    add(&["--name", s(&c["Name"]).trim_start_matches('/')]);
    let id = s(&c["Id"]);
    let mode = s(&host["NetworkMode"]);
    let hostname = s(&config["Hostname"]);
    if !hostname.is_empty() && !id.starts_with(hostname) && mode != "host" {
        add(&["--hostname", hostname]);
    }
    let mut ports: Vec<_> = entries(&host["PortBindings"]).collect();
    ports.sort_by_key(|(p, _)| crate::run::parse_inside(p));
    for (inside, list) in ports {
        let inside = inside.strip_suffix("/tcp").unwrap_or(inside);
        for b in list.as_array().into_iter().flatten() {
            let (ip, port) = (s(&b["HostIp"]), s(&b["HostPort"]));
            let ip = if ip.contains(':') { format!("[{ip}]:") } else if ip.is_empty() { String::new() } else { format!("{ip}:") };
            let at = if port.is_empty() && ip.is_empty() { inside.to_string() } else { format!("{ip}{port}:{inside}") };
            add(&["-p", &at]);
        }
    }
    if host["PublishAllPorts"] == true {
        add(&["-P"]);
    }
    for (port, _) in own_map(&config["ExposedPorts"], &own["ExposedPorts"]).iter().filter(|(p, _)| host["PortBindings"][p.as_str()].is_null()) {
        add(&["--expose", port]);
    }
    for e in own_list(&config["Env"], &own["Env"]) {
        add(&["-e", &e]);
    }
    let binds = strs(&host["Binds"]);
    for b in &binds {
        add(&["-v", b]);
    }
    for m in host["Mounts"].as_array().into_iter().flatten() {
        let (kind, from, to) = (s(&m["Type"]), s(&m["Source"]), s(&m["Target"]));
        let from = if from.is_empty() { String::new() } else { format!(",source={from}") };
        add(&["--mount", &format!("type={kind}{from},target={to}{}", if m["ReadOnly"] == true { ",readonly" } else { "" })]);
    }
    for (path, options) in entries(&host["Tmpfs"]) {
        add(&["--tmpfs", &if s(options).is_empty() { path.clone() } else { format!("{path}:{}", s(options)) }]);
    }
    for v in strs(&host["VolumesFrom"]) {
        add(&["--volumes-from", &v]);
    }
    let networks: Vec<(&String, &Value)> = entries(&c["NetworkSettings"]["Networks"]).collect();
    if !matches!(mode, "" | "default" | "bridge") {
        add(&["--network", mode]);
        for (name, n) in &networks {
            if name.as_str() != mode {
                add(&["--network", name]);
            }
            for a in strs(&n["Aliases"]).iter().filter(|a| !id.starts_with(a.as_str())) {
                add(&["--network-alias", a]);
            }
            if !s(&n["IPAMConfig"]["IPv4Address"]).is_empty() {
                add(&["--ip", s(&n["IPAMConfig"]["IPv4Address"])]);
            }
        }
    }
    match (s(&host["RestartPolicy"]["Name"]), host["RestartPolicy"]["MaximumRetryCount"].as_u64().unwrap_or(0)) {
        ("" | "no", _) => {}
        ("on-failure", n) if n > 0 => add(&["--restart", &format!("on-failure:{n}")]),
        (p, _) => add(&["--restart", p]),
    }
    for (flag, key) in [("--user", "User"), ("--workdir", "WorkingDir"), ("--stop-signal", "StopSignal")] {
        if !s(&config[key]).is_empty() && config[key] != own[key] {
            add(&[flag, s(&config[key])]);
        }
    }
    for (k, v) in own_map(&config["Labels"], &own["Labels"]).iter().filter(|(k, _)| !is_compose(k)) {
        add(&["--label", &format!("{k}={}", s(v))]);
    }
    for (flag, on) in [("--privileged", &host["Privileged"]), ("--read-only", &host["ReadonlyRootfs"]), ("--init", &host["Init"])] {
        if *on == true {
            add(&[flag]);
        }
    }
    for (flag, key) in [("--cap-add", "CapAdd"), ("--cap-drop", "CapDrop"), ("--security-opt", "SecurityOpt"), ("--group-add", "GroupAdd"), ("--dns", "Dns"), ("--dns-search", "DnsSearch"), ("--add-host", "ExtraHosts")] {
        for v in strs(&host[key]) {
            add(&[flag, &v]);
        }
    }
    for d in host["Devices"].as_array().into_iter().flatten() {
        add(&["--device", &format!("{}:{}", s(&d["PathOnHost"]), s(&d["PathInContainer"]))]);
    }
    for (flag, key, usual) in [("--pid", "PidMode", ""), ("--ipc", "IpcMode", "private"), ("--uts", "UTSMode", "")] {
        if !s(&host[key]).is_empty() && s(&host[key]) != usual {
            add(&[flag, s(&host[key])]);
        }
    }
    let bytes = |key: &str| host[key].as_u64().filter(|n| *n > 0);
    if let Some(n) = bytes("Memory") {
        add(&["--memory", &short_bytes(n)]);
    }
    if let Some(n) = bytes("NanoCpus") {
        add(&["--cpus", &(n as f64 / 1e9).to_string()]);
    }
    if let Some(n) = bytes("ShmSize").filter(|n| *n != 64 << 20) {
        add(&["--shm-size", &short_bytes(n)]);
    }
    for u in host["Ulimits"].as_array().into_iter().flatten() {
        add(&["--ulimit", &format!("{}={}:{}", s(&u["Name"]), u["Soft"], u["Hard"])]);
    }
    for (k, v) in entries(&host["Sysctls"]) {
        add(&["--sysctl", &format!("{k}={}", s(v))]);
    }
    let health = &config["Healthcheck"];
    if *health != own["Healthcheck"] && health.is_object() {
        let test = strs(&health["Test"]);
        match test.first().map(String::as_str) {
            Some("NONE") => add(&["--no-healthcheck"]),
            Some("CMD-SHELL") => add(&["--health-cmd", &test[1..].join(" ")]),
            Some(_) => add(&["--health-cmd", &test[1..].iter().map(|w| crate::run::quote(w)).collect::<Vec<_>>().join(" ")]),
            None => {}
        }
        for (flag, key) in [("--health-interval", "Interval"), ("--health-timeout", "Timeout"), ("--health-start-period", "StartPeriod")] {
            if let Some(n) = health[key].as_u64().filter(|n| *n > 0) {
                add(&[flag, &short_time(n)]);
            }
        }
        if let Some(n) = health["Retries"].as_u64().filter(|n| *n > 0) {
            add(&["--health-retries", &n.to_string()]);
        }
    }
    if let Some(arch) = image["Architecture"].as_str().filter(|a| *a != "arm64") {
        add(&["--platform", &format!("linux/{arch}")]);
    }
    // `docker run` takes one word for the entrypoint. The others go before the command.
    let entrypoint = strs(&config["Entrypoint"]);
    let mut last = vec![s(&config["Image"]).to_string()];
    let replaced = config["Entrypoint"] != own["Entrypoint"] && !entrypoint.is_empty();
    if replaced {
        add(&["--entrypoint", &entrypoint[0]]);
        last.extend(entrypoint[1..].iter().cloned());
    }
    if replaced || config["Cmd"] != own["Cmd"] {
        last.extend(strs(&config["Cmd"]));
    }
    out.push(last);
    out
}

/// A folder inside a container as Docker writes it down: "/data/" is "/data".
fn clean(path: &str) -> String {
    let mut parts = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

/// What `POST /containers/create` needs to make this container again. What it got from its image is left out,
/// so that a newer image brings its own.
pub fn create_again(c: &Value, image: &Value) -> Value {
    let own = &image["Config"];
    let mut body = c["Config"].clone();
    for key in ["Cmd", "Entrypoint", "WorkingDir", "User", "StopSignal", "Healthcheck", "Shell", "OnBuild"] {
        // An entrypoint of its own comes with a command of its own, even if that's none.
        let keep = key == "Cmd" && body["Entrypoint"].is_array() && body["Entrypoint"] != own["Entrypoint"];
        if body[key] == own[key] && !keep {
            body.as_object_mut().map(|b| b.remove(key));
        }
    }
    body["Env"] = json!(own_list(&c["Config"]["Env"], &own["Env"]));
    for key in ["Labels", "ExposedPorts", "Volumes"] {
        body[key] = Value::Object(own_map(&c["Config"][key], &own[key]));
    }
    let id = s(&c["Id"]);
    if id.starts_with(s(&body["Hostname"])) {
        body.as_object_mut().map(|b| b.remove("Hostname"));
    }
    let mut host = c["HostConfig"].clone();
    host["ContainerIDFile"] = json!("");
    // Volumes without a name are only known from what's mounted. The new container has to get the same ones, or it
    // would start with empty ones.
    let mounted: Vec<&Value> = c["Mounts"].as_array().into_iter().flatten().filter(|m| m["Type"] == "volume").collect();
    for m in host.get_mut("Mounts").and_then(Value::as_array_mut).into_iter().flatten() {
        if m["Type"] == "volume" && s(&m["Source"]).is_empty() {
            if let Some(v) = mounted.iter().find(|v| clean(s(&v["Destination"])) == clean(s(&m["Target"]))) {
                m["Source"] = v["Name"].clone();
            }
        }
    }
    let mut binds = strs(&host["Binds"]);
    let there: Vec<String> = binds.iter().filter_map(|b| b.split(':').nth(1).map(clean)).chain(host["Mounts"].as_array().into_iter().flatten().map(|m| clean(s(&m["Target"])))).collect();
    for m in mounted {
        let to = s(&m["Destination"]);
        if !there.contains(&clean(to)) {
            binds.push(format!("{}:{to}{}", s(&m["Name"]), if m["RW"] == false { ":ro" } else { "" }));
        }
    }
    host["Binds"] = json!(binds);
    body["HostConfig"] = host;
    let mode = s(&c["HostConfig"]["NetworkMode"]);
    if !(mode == "host" || mode == "none" || mode.starts_with("container:")) {
        let mut networks = Map::new();
        for (name, n) in entries(&c["NetworkSettings"]["Networks"]) {
            let aliases: Vec<String> = strs(&n["Aliases"]).into_iter().filter(|a| !id.starts_with(a.as_str())).collect();
            networks.insert(name.clone(), json!({"Aliases": aliases, "IPAMConfig": n["IPAMConfig"], "Links": n["Links"], "DriverOpts": n["DriverOpts"]}));
        }
        body["NetworkingConfig"] = json!({"EndpointsConfig": networks});
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::as_text;

    fn image() -> Value {
        json!({"Architecture": "arm64", "Config": {
            "Env": ["PATH=/bin", "V=1"], "Entrypoint": ["/entry.sh"], "Cmd": ["nginx"], "WorkingDir": "/", "Labels": {"maintainer": "x"},
            "ExposedPorts": {"80/tcp": {}}, "Volumes": {"/data": {}}, "StopSignal": "SIGQUIT",
        }})
    }

    fn container() -> Value {
        json!({
            "Id": "abcdef0123456789", "Name": "/web", "Image": "sha256:old", "Created": "2026-12-27T12:00:00Z", "RestartCount": 2,
            "Config": {
                "Image": "nginx:1", "Hostname": "abcdef012345", "Env": ["DB_PASSWORD=hunter2", "MODE=a b", "PATH=/bin", "V=1"],
                "Entrypoint": ["/entry.sh"], "Cmd": ["nginx", "-g", "daemon off;"], "WorkingDir": "/", "StopSignal": "SIGQUIT",
                "Labels": {"maintainer": "x", "team": "blue", "com.docker.compose.project": "shop"}, "ExposedPorts": {"80/tcp": {}}, "Volumes": {"/data": {}},
            },
            "HostConfig": {
                "NetworkMode": "shop_default", "Binds": ["/Users/me/site:/site:ro"], "PortBindings": {"80/tcp": [{"HostIp": "", "HostPort": "8080"}], "53/udp": [{"HostIp": "127.0.0.1", "HostPort": "5353"}]},
                "RestartPolicy": {"Name": "on-failure", "MaximumRetryCount": 3}, "Memory": 536870912, "NanoCpus": 1500000000u64, "ShmSize": 67108864, "IpcMode": "private", "VolumesFrom": null,
            },
            "Mounts": [
                {"Type": "volume", "Name": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "Destination": "/data", "RW": true},
                {"Type": "bind", "Source": "/Users/me/site", "Destination": "/site", "RW": false},
            ],
            "NetworkSettings": {
                "Ports": {"80/tcp": [{"HostIp": "127.0.0.1", "HostPort": "8080"}], "9/tcp": null},
                "Networks": {"shop_default": {"Aliases": ["web", "abcdef012345"], "IPAddress": "172.18.0.2", "DNSNames": ["shop-web-1", "web", "abcdef012345"], "IPAMConfig": null}},
            },
            "State": {"Status": "exited", "Running": false, "ExitCode": 137, "OOMKilled": true, "StartedAt": "2026-12-27T12:00:00Z", "FinishedAt": "2026-12-27T12:01:00Z"},
        })
    }

    fn values(all: &[Section], title: &str) -> Vec<(String, String)> {
        all.iter().filter(|s| s.title == title).flat_map(|s| &s.rows).map(|r| (r.name.clone(), r.value.clone())).collect()
    }

    #[test]
    fn answers_the_usual_questions() {
        let all = sections(&container(), &["web.firdock.local".into()], Some("web.firdock.local:80"));
        let now = values(&all, "Now");
        let get = |n: &str| now.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str()).unwrap_or("-");
        assert_eq!((get("Status"), get("Exit code"), get("")), ("Stopped", "137", "It used more memory than it was allowed, so Linux ended it."));
        assert_eq!((get("Starts again"), get("Restarted"), get("Command")), ("After a failure, up to 3 times", "2 times", "/entry.sh nginx -g 'daemon off;'"));
        assert_eq!(values(&all, "Addresses")[0], ("localhost:8080".into(), "Port 80 in the container".into()));
        assert_eq!(values(&all, "Volumes and folders"), [("/data".into(), "Volume without a name (0123456789ab…)".into()), ("/site".into(), "/Users/me/site, read only".into())]);
        assert_eq!(values(&all, "Networks")[1].1, "Other containers there find it as shop-web-1, web");
        assert_eq!(values(&all, "Limits and rights"), [("Memory".into(), "At most 537 MB".into()), ("Processor".into(), "At most 1.5 cores".into())]);
        let secret = all.iter().flat_map(|s| &s.rows).find(|r| r.name == "DB_PASSWORD").unwrap();
        assert_eq!(secret.kind, Kind::Secret);
    }

    #[test]
    fn health_shows_what_the_last_checks_said() {
        let mut c = container();
        c["State"] = json!({"Status": "running", "Running": true, "StartedAt": "2026-12-27T12:00:00Z", "Health": {"Status": "unhealthy", "FailingStreak": 4, "Log": [
            {"Start": "2026-12-27T12:00:00Z", "ExitCode": 0, "Output": ""}, {"Start": "2026-12-27T12:00:05Z", "ExitCode": 1, "Output": "no route\n"}]}});
        c["Config"]["Healthcheck"] = json!({"Test": ["CMD-SHELL", "curl -f localhost"], "Interval": 5_000_000_000u64});
        let h = values(&sections(&c, &[], None), "Health");
        assert_eq!(h[0].1, "Unhealthy: the last 4 checks failed");
        assert_eq!((h[1].1.as_str(), h[2].1.as_str()), ("curl -f localhost", "5 s"));
        assert_eq!((h[3].1.as_str(), h[4].1.as_str()), ("no route", "Exit code 0, without a word"), "the newest first");
        assert!(values(&sections(&c, &[], None), "Now").iter().all(|(k, _)| k != "Exit code"), "it's still running");
    }

    #[test]
    fn search_never_finds_a_secret_by_its_value() {
        let all = sections(&container(), &[], None);
        assert!(search(&all, "hunter2").is_empty());
        assert_eq!(search(&all, "db_pass")[0].rows.len(), 1);
        assert_eq!(search(&all, "networks")[0].rows.len(), 2);
        assert_eq!(search(&all, " "), all);
    }

    #[test]
    fn exit_codes_mean_something() {
        assert!(exit_meaning(127, false).contains("no such command") && exit_meaning(143, false).contains("asked to stop"));
        assert_eq!(exit_meaning(138, false), "It was ended by signal 10.");
        assert_eq!((short_bytes(1 << 30), short_bytes(1000), short_time(5_000_000_000), short_time(1_500_000_000)), ("1g".into(), "1000".into(), "5s".into(), "1500ms".into()));
        assert!(exit_meaning(3, false).contains("logs") && exit_meaning(255, false).contains("logs"));
    }

    #[test]
    fn the_command_leaves_out_what_the_image_says() {
        assert_eq!(
            as_text(&docker_run(&container(), &image())),
            "docker run -d \\\n  --name web \\\n  -p 127.0.0.1:5353:53/udp \\\n  -p 8080:80 \\\n  -e DB_PASSWORD=hunter2 \\\n  -e 'MODE=a b' \\\n  -v /Users/me/site:/site:ro \\\n  --network shop_default \\\n  --network-alias web \\\n  --restart on-failure:3 \\\n  --label team=blue \\\n  --memory 512m \\\n  --cpus 1.5 \\\n  nginx:1 nginx -g 'daemon off;'"
        );
        let mut c = container();
        c["Config"]["Entrypoint"] = json!(["sh", "-c"]);
        c["Config"]["Cmd"] = json!(["echo hi"]);
        let text = as_text(&docker_run(&c, &image()));
        assert!(text.ends_with("--entrypoint sh \\\n  nginx:1 -c 'echo hi'"), "{text}");
    }

    /// A new container with an empty volume, and the old one deleted, looks like all data is lost.
    #[test]
    fn made_again_it_has_the_same_volumes_even_those_without_a_name() {
        let mut c = container();
        c["HostConfig"]["Mounts"] = json!([
            {"Type": "volume", "Target": "/db/"},
            {"Type": "volume", "Source": "named", "Target": "/named"},
            {"Type": "tmpfs", "Target": "/fast"},
        ]);
        let volume = |name: &str, to: &str| json!({"Type": "volume", "Name": name, "Destination": to, "RW": true});
        c["Mounts"] = json!([volume("aaa", "/db"), volume("named", "/named"), volume("bbb", "/data"), volume("ccc", "/site")]);
        for from in [Value::Null, json!(["other"])] {
            c["HostConfig"]["VolumesFrom"] = from;
            let host = &create_again(&c, &image())["HostConfig"];
            assert_eq!(host["Mounts"], json!([{"Type": "volume", "Source": "aaa", "Target": "/db/"}, {"Type": "volume", "Source": "named", "Target": "/named"}, {"Type": "tmpfs", "Target": "/fast"}]));
            assert_eq!(host["Binds"], json!(["/Users/me/site:/site:ro", "bbb:/data"]));
        }
        assert_eq!((clean("/a//b/./c/.."), clean("/")), ("/a/b".into(), "/".into()));
    }

    #[test]
    fn made_again_it_keeps_its_own_and_takes_the_new_images_rest() {
        let body = create_again(&container(), &image());
        assert_eq!(body["Env"], json!(["DB_PASSWORD=hunter2", "MODE=a b"]));
        assert_eq!(body["Labels"], json!({"team": "blue", "com.docker.compose.project": "shop"}));
        assert!(body["Entrypoint"].is_null() && body["WorkingDir"].is_null() && body["StopSignal"].is_null() && body["Hostname"].is_null());
        assert_eq!(body["Cmd"], json!(["nginx", "-g", "daemon off;"]));
        assert_eq!(body["Image"], "nginx:1");
        // The volume without a name has the data. A new one would come up empty.
        assert_eq!(body["HostConfig"]["Binds"], json!(["/Users/me/site:/site:ro", "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef:/data"]));
        assert_eq!(body["NetworkingConfig"]["EndpointsConfig"]["shop_default"]["Aliases"], json!(["web"]));
        let mut c = container();
        c["Config"]["Cmd"] = image()["Config"]["Cmd"].clone();
        assert!(create_again(&c, &image())["Cmd"].is_null(), "the image's own command");
        c["Config"]["Entrypoint"] = json!(["sh"]);
        assert_eq!(create_again(&c, &image())["Cmd"], json!(["nginx"]), "goes with the entrypoint it was given");
        c["HostConfig"]["NetworkMode"] = json!("host");
        assert!(create_again(&c, &image())["NetworkingConfig"].is_null());
    }
}
