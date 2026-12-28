// `firdock setup`: gets a Mac ready for Firdock, step by step, and puts everything back again. The app's first
// sheet and its settings run the same commands with --json, so there's one way in which all of this is done.
mod client;
mod docker;
mod https;
mod mac;
mod profile;
mod record;
mod socket;
mod ssh;

use crate::{ask, channel, dns::SUFFIX, Paths};
use docker::Docker;
use mac::Mac;
use record::Record;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const USAGE: &str = "Usage: firdock setup [options] [step...]

It asks about each step, or does the ones you name:

  context   Adds a Docker context for Firdock and leaves the current one alone
  current   Makes it the current one, so plain `docker` goes to Firdock
  path      Puts firdock, and docker if you have none, in the PATH of new terminal windows
  ssh       Lets ssh, scp, rsync and editors reach your Linux machines: ssh ubuntu@firdock
  socket    Lets programs find Firdock that look for Docker at /var/run/docker.sock (needs an administrator's password)
  domains   Leads names like web.firdock.local to your containers (needs an administrator's password)
  https     Lets browsers trust them, with a certificate for these names only (macOS asks for your password)
  login     Starts Firdock when you log in

  --yes     Does every step without asking
  --status  Shows how things are, and changes nothing
  --undo    Puts back what was there before: everything, or the steps you name
  --json    Prints one JSON object per line
";
/// macOS notices a new file in /etc/resolver by itself, but not at once.
const RESOLVER_PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Step {
    Context,
    Current,
    Path,
    Ssh,
    Socket,
    Domains,
    Https,
    Login,
}
const STEPS: [(Step, &str); 8] =
    [(Step::Context, "context"), (Step::Current, "current"), (Step::Path, "path"), (Step::Ssh, "ssh"), (Step::Socket, "socket"), (Step::Domains, "domains"), (Step::Https, "https"), (Step::Login, "login")];

fn name(step: Step) -> &'static str {
    STEPS.iter().find(|(s, _)| *s == step).map_or("", |(_, n)| n)
}

/// How a step is now, found out by looking.
#[derive(Debug, PartialEq)]
struct State {
    on: bool,
    says: String,
    problem: Option<String>,
    /// Who has what this step would take over.
    other: Option<String>,
}

impl State {
    fn new(on: bool, says: impl Into<String>) -> State {
        State { on, says: says.into(), problem: None, other: None }
    }

    fn but(self, problem: Option<String>) -> State {
        State { problem, ..self }
    }

    fn json(&self, step: Step) -> Value {
        json!({"step": name(step), "on": self.on, "says": self.says, "problem": self.problem, "other": self.other})
    }
}

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// The docker command for Firdock's own use.
pub fn docker_command() -> Option<PathBuf> {
    client::docker(&std::env::current_exe().and_then(std::fs::canonicalize).ok()?)
}

struct Setup<'a> {
    p: &'a Paths,
    mac: Mac,
    /// This program, wherever links lead to it from.
    exe: PathBuf,
    record: Record,
}

impl Setup<'_> {
    fn new(p: &Paths) -> Result<Setup<'_>, String> {
        let exe = std::env::current_exe().and_then(std::fs::canonicalize).map_err(|e| e.to_string())?;
        crate::home::prepare(p)?;
        Ok(Setup { p, mac: Mac::new()?, exe, record: Record::load(&p.home) })
    }

    fn host(&self) -> String {
        format!("unix://{}", self.p.docker_sock)
    }

    /// Its folder of commands.
    fn bin(&self) -> PathBuf {
        Path::new(&self.p.home).join("bin")
    }

    /// The VM's address while it runs. Asking never starts it.
    fn vm(&self) -> Option<String> {
        // What follows in the next lines are problems.
        ask(self.p, "status")?.lines().next()?.trim().strip_prefix("running ").map(String::from)
    }

    /// macOS runs an app that was opened where it was downloaded from a place that's gone once it quits.
    fn settled(&self) -> Result<(), String> {
        let exe = self.exe.display().to_string();
        let passing = exe.contains("/AppTranslocation/") || exe.starts_with("/Volumes/");
        (!passing).then_some(()).ok_or("Move Firdock to your Applications folder first, and open it from there.".into())
    }

    fn state(&self, step: Step) -> State {
        match step {
            Step::Context => self.context(),
            Step::Current => self.current().unwrap_or_else(|e| State::new(false, "It isn't known where docker goes.").but(Some(e))),
            Step::Path => self.path(),
            Step::Ssh => self.ssh(),
            Step::Socket => self.socket(),
            Step::Domains => self.domains(),
            Step::Https => self.https(),
            Step::Login => self.login(),
        }
    }

    fn on(&mut self, step: Step) -> Result<(), String> {
        match step {
            Step::Context => self.add_context(),
            Step::Current => self.make_current(),
            Step::Path => self.add_path(),
            Step::Ssh => self.add_ssh(),
            Step::Socket => self.add_socket(),
            Step::Domains => self.add_domains(),
            Step::Https => self.trust(),
            Step::Login => self.settled().and_then(|_| self.login_item("on")).map(|_| ()),
        }
    }

    fn undo(&mut self, step: Step) -> Result<(), String> {
        match step {
            Step::Context => self.remove_context(),
            Step::Current => self.give_back_current(),
            Step::Path => self.remove_path(),
            Step::Ssh => self.remove_ssh(),
            Step::Socket => self.remove_socket(),
            Step::Domains => self.remove_domains(),
            Step::Https => self.distrust(),
            Step::Login => self.login_item("off").map(|_| ()),
        }?;
        self.record.tidy(&self.mac)
    }

    /// Whether undoing it has anything to do, so nobody is asked for a password for nothing.
    fn undoable(&self, step: Step) -> bool {
        let kept = match step {
            Step::Context => self.record.get("context").is_some(),
            Step::Current => self.record.get("current").is_some(),
            Step::Path => self.bin().exists() || self.record.get("profiles").is_some(),
            Step::Ssh => crate::ssh::is_ready(&self.p.home),
            Step::Socket => self.record.get("socket").is_some(),
            Step::Https => !self.record.list("trusted").is_empty(),
            Step::Domains | Step::Login => false,
        };
        kept || self.state(step).on
    }

    fn context(&self) -> State {
        let name = channel::context();
        match Docker::new(&self.mac).host(name) {
            Some(h) if h == self.host() => State::new(true, format!("docker --context {name} goes to {}.", channel::name())),
            Some(h) => State::new(false, format!("The context {name} leads somewhere else: {h}")),
            None => State::new(false, format!("Docker has no context named {name} yet.")),
        }
    }

    fn add_context(&mut self) -> Result<(), String> {
        let (name, docker) = (channel::context(), Docker::new(&self.mac));
        if docker.host(name).as_deref() == Some(&self.host()) {
            return Ok(());
        }
        let file = docker.context_file(name);
        self.record.keep("context", std::fs::read_to_string(&file).ok().into())?;
        self.record.write(&self.mac, &file, &Docker::context_text(name, channel::name(), &self.host()), 0o644)
    }

    fn remove_context(&mut self) -> Result<(), String> {
        // docker refuses to do anything when the current context is gone.
        self.give_back_current()?;
        let docker = Docker::new(&self.mac);
        let (file, before) = (docker.context_file(channel::context()), self.record.get("context").cloned());
        if docker.host(channel::context()).as_deref() == Some(&self.host()) {
            match before.as_ref().and_then(Value::as_str) {
                Some(text) => self.mac.write(&file, text, 0o644)?,
                None => {
                    self.mac.remove(&file)?;
                    file.parent().map(|f| self.mac.remove_folder(f));
                }
            }
        }
        self.record.take("context").map(|_| ())
    }

    fn current(&self) -> Result<State, String> {
        let docker = Docker::new(&self.mac);
        let current = docker.current()?;
        let ours = current.as_deref() == Some(channel::context()) && self.context().on;
        let other = docker.whom(current.as_deref()).filter(|_| !ours);
        let elsewhere = docker.overruled.as_ref().filter(|(_, v)| *v != self.host() && v != channel::context());
        let wins = elsewhere.map(|(k, _)| format!("{k} is set in your shell's startup files, and docker goes by that instead. Take it out there."));
        let says = match &other {
            _ if ours => format!("docker goes to {}.", channel::name()),
            Some(o) => format!("docker goes to {o}."),
            None => "docker finds no engine.".into(),
        };
        Ok(State { other, ..State::new(ours, says).but(wins) })
    }

    fn make_current(&mut self) -> Result<(), String> {
        self.add_context()?;
        let docker = Docker::new(&self.mac);
        let current = docker.current()?;
        if current.as_deref() == Some(channel::context()) {
            return Ok(());
        }
        // What was noted the last time may no longer be what the user had.
        self.record.take("current")?;
        self.record.keep("current", current.into())?;
        let made = docker.config_file().symlink_metadata().is_err();
        docker.set_current(Some(channel::context()))?;
        if made {
            self.record.add("made", &docker.config_file().display().to_string())?;
        }
        Ok(())
    }

    fn give_back_current(&mut self) -> Result<(), String> {
        let docker = Docker::new(&self.mac);
        // If the user has moved on to another one, that's how it stays.
        if docker.current()?.as_deref() == Some(channel::context()) {
            let before = self.record.get("current").and_then(Value::as_str).filter(|c| *c == "default" || docker.host(c).is_some());
            docker.set_current(before)?;
        }
        self.record.take("current").map(|_| ())
    }

    fn path(&self) -> State {
        let command = channel::context();
        let env = match self.mac.environment() {
            Ok(e) => e,
            Err(e) => return State::new(false, "It isn't known what your terminal finds.").but(Some(e)),
        };
        let path = env.get("PATH").map(String::as_str).unwrap_or_default();
        let found = client::which(command, path);
        let on = found.as_ref().is_some_and(|f| same_file(f, &self.exe));
        let docker = client::which("docker", path);
        let which = match &docker {
            None => String::new(),
            Some(f) if f.starts_with(self.bin()) => " docker is the one that came with Firdock.".into(),
            Some(f) => format!(" docker is the one in {}.", self.mac.short(f.parent().unwrap_or(f))),
        };
        let says = match found {
            _ if on => format!("New terminal windows know {command}.{which}"),
            Some(f) => format!("In terminal windows {command} is another one, {}.{which}", self.mac.short(&f)),
            None => format!("Terminal windows don't know {command}.{which}"),
        };
        let line = profile::place(&self.mac, "").ok().filter(|(f, _)| !on && std::fs::read_to_string(f).is_ok_and(|t| profile::has_line(&t)));
        let lost = line.map(|(f, _)| format!("The line for it is in {}, but something that your shell reads later sets the PATH anew. Move the line to the end of that.", self.mac.short(&f)));
        State::new(on, says).but(lost.or_else(|| self.missing(on, docker.is_some(), path)))
    }

    /// What will keep docker from working in a terminal, whoever it belongs to. With `on` set, nothing is about to
    /// be linked any more.
    fn missing(&self, on: bool, found: bool, path: &str) -> Option<String> {
        const BREW: &str = "brew install docker docker-compose docker-buildx";
        if !found && client::own(&self.exe, "docker").is_none() {
            return Some(format!("There's no docker command on this Mac. Install one with: {BREW}"));
        }
        let docker = Docker::new(&self.mac);
        if let Some(helper) = docker.config().ok()?["credsStore"].as_str().map(|s| format!("docker-credential-{s}")) {
            if client::which(&helper, path).is_none() {
                return Some(format!("docker can't sign in or pull, because {helper} is gone. Take the line with credsStore out of {}.", self.mac.short(&docker.config_file())));
            }
        }
        client::PLUGINS.iter().find_map(|p| {
            let word = p.replace('-', " ");
            let spare = client::installed_plugin(&self.mac, p).or_else(|| client::own(&self.exe, p));
            match client::plugin(&self.mac, &docker, p) {
                Err(dead) => Some(format!("{word} doesn't work, because {} leads to an app that's gone. Delete that link, then turn this off and on again.", self.mac.short(&dead))),
                Ok(None) if spare.is_some() => on.then(|| format!("{word} is installed where docker doesn't look for it. Turn this off and on again to link it.")),
                Ok(None) if found => Some(format!("{word} isn't installed. Get it with: brew install {p}")),
                Ok(_) => None,
            }
        })
    }

    fn add_path(&mut self) -> Result<(), String> {
        self.settled()?;
        let (file, line) = profile::place(&self.mac, &self.bin().display().to_string())?;
        self.link_commands()?;
        self.add_plugins()?;
        let text = match std::fs::read_to_string(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{} can't be read: {}", file.display(), mac::reason(&e))),
            text => text.unwrap_or_default(),
        };
        if let Some(new) = profile::added(&text, &line) {
            self.record.add("profiles", &file.display().to_string())?;
            self.record.write(&self.mac, &file, &new, 0o644).map_err(|e| format!("{e}\nAdd this line yourself: {line}"))?;
        }
        self.mac.forget_environment();
        Ok(())
    }

    /// `firdock`, and the docker commands that came with the app. An app that has moved gets them again.
    fn link_commands(&self) -> Result<(), String> {
        let bin = self.bin();
        std::fs::create_dir_all(&bin).map_err(|e| format!("{}: {}", bin.display(), mac::reason(&e)))?;
        let own = ["docker", "docker-compose", "docker-buildx"].map(|n| (n, client::own(&self.exe, n)));
        for (n, to) in [(channel::context(), Some(self.exe.clone()))].into_iter().chain(own) {
            let at = bin.join(n);
            // A file that isn't a link isn't ours.
            if std::fs::read_link(&at).ok() == to || (at.exists() && !at.is_symlink()) {
                continue;
            }
            let _ = std::fs::remove_file(&at);
            if let Some(to) = to {
                std::os::unix::fs::symlink(to, &at).map_err(|e| format!("{}: {}", at.display(), mac::reason(&e)))?;
            }
        }
        Ok(())
    }

    /// `docker compose` and `docker buildx`, for someone who has none. Whatever is at their place stays, even if it
    /// leads nowhere.
    fn add_plugins(&mut self) -> Result<(), String> {
        let docker = Docker::new(&self.mac);
        for name in client::PLUGINS {
            let to = client::installed_plugin(&self.mac, name).or_else(|| Some(self.bin().join(name)).filter(|f| f.exists()));
            let (Ok(None), Some(to)) = (client::plugin(&self.mac, &docker, name), to) else { continue };
            let folder = docker.dir.join("cli-plugins");
            self.record.folder(&self.mac, &folder)?;
            self.mac.link(&to, &folder.join(name))?;
            self.record.add("plugins", &folder.join(name).display().to_string())?;
        }
        Ok(())
    }

    fn remove_path(&mut self) -> Result<(), String> {
        let bin = self.bin();
        for link in self.record.list("plugins") {
            let to = std::fs::read_link(&link).unwrap_or_default();
            // Another app may have put its own there since.
            if to.starts_with(&bin) || Some(&to) == client::installed_plugin(&self.mac, &Path::new(&link).file_name().unwrap_or_default().to_string_lossy()).as_ref() {
                self.mac.remove(Path::new(&link))?;
            }
        }
        self.record.take("plugins")?;
        // More than one if the user has changed shells.
        let known = self.record.list("profiles").into_iter().map(PathBuf::from);
        for file in known.chain(profile::place(&self.mac, "").ok().map(|p| p.0)) {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if profile::has_line(&text) {
                self.mac.write(&file, &profile::without_line(&text), 0o644)?;
            }
        }
        self.record.take("profiles")?;
        // Only what's ours, and the folder if nothing else is in it.
        for at in [channel::context(), "docker", "docker-compose", "docker-buildx"].map(|n| bin.join(n)).iter().filter(|at| at.is_symlink()) {
            let _ = std::fs::remove_file(at);
        }
        let _ = std::fs::remove_dir(&bin);
        self.mac.forget_environment();
        Ok(())
    }

    fn resolver(&self) -> PathBuf {
        self.mac.at("/etc/resolver").join(SUFFIX)
    }

    fn domains(&self) -> State {
        let text = std::fs::read_to_string(self.resolver()).unwrap_or_default();
        let port = text.lines().find_map(|l| l.strip_prefix("port")?.trim().parse::<u16>().ok());
        if !text.contains("nameserver 127.0.0.1") || port != Some(channel::dns_port()) {
            let other = (!text.trim().is_empty()).then(|| if port.is_some_and(|p| matches!(p, 15353 | 15354)) { "the other Firdock".to_string() } else { "something else".into() });
            let says = other.as_ref().map_or(format!("Names like web.{SUFFIX} lead nowhere."), |o| format!("Names like web.{SUFFIX} lead to {o}."));
            return State { other, ..State::new(false, says) };
        }
        let problem = self.vm().and_then(|ip| match self.look_up() {
            Some(found) if found == ip => None,
            Some(_) => Some(format!("Another Firdock answers for these names, because it was started first (port {}). Stop that one, then restart this one.", channel::dns_port())),
            None => Some(format!("macOS doesn't find these names. Something else may be using port {}, or a VPN looks after names instead.", channel::dns_port())),
        });
        State::new(true, format!("Names like web.{SUFFIX} lead to your containers.")).but(problem)
    }

    /// What macOS itself finds for such a name, which is what a browser gets.
    fn look_up(&self) -> Option<String> {
        let said = self.mac.run(&self.mac.at("/usr/bin/dscacheutil"), &["-q", "host", "-a", "name", &format!("setup.{SUFFIX}")]).ok()?;
        said.lines().find_map(|l| l.strip_prefix("ip_address:")).map(|ip| ip.trim().to_string())
    }

    fn add_domains(&mut self) -> Result<(), String> {
        let state = self.domains();
        if state.on {
            return Ok(());
        }
        let (file, folder) = (self.resolver(), self.mac.at("/etc/resolver"));
        self.record.keep("resolver", json!({"text": std::fs::read_to_string(&file).ok(), "folder": folder.exists()}))?;
        let text = format!("# {0} answers for these names. To undo: {1} setup --undo domains\nnameserver 127.0.0.1\nport {2}\n", channel::name(), channel::context(), channel::dns_port());
        let why = format!("{} adds the file {}, so that names like web.{SUFFIX} lead to your containers.", channel::name(), file.display());
        self.write_resolver(&text, &why).inspect_err(|_| {
            let _ = self.record.take("resolver");
        })?;
        let begin = Instant::now();
        while self.vm().is_some_and(|ip| self.look_up() != Some(ip)) && begin.elapsed() < RESOLVER_PATIENCE {
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    fn write_resolver(&self, text: &str, why: &str) -> Result<(), String> {
        let (file, folder) = (quoted(&self.resolver().display().to_string()), quoted(&self.mac.at("/etc/resolver").display().to_string()));
        self.mac.as_admin(&format!("/bin/mkdir -p {folder} && /usr/bin/printf %s {} > {file} && /bin/chmod 644 {file}", quoted(text)), why)
    }

    fn remove_domains(&mut self) -> Result<(), String> {
        let before = self.record.get("resolver").cloned().unwrap_or(json!({"folder": true}));
        // Someone else's by now, or gone already.
        if self.domains().on {
            let file = self.resolver();
            let why = format!("{} removes the file {} again.", channel::name(), file.display());
            match before["text"].as_str() {
                Some(text) => self.write_resolver(text, &format!("{} puts back what was in {}.", channel::name(), file.display()))?,
                None => {
                    let folder = if before["folder"] == false { format!("; /bin/rmdir {} 2>/dev/null; true", quoted(&self.mac.at("/etc/resolver").display().to_string())) } else { String::new() };
                    self.mac.as_admin(&format!("/bin/rm -f {}{folder}", quoted(&file.display().to_string())), &why)?
                }
            }
        }
        self.record.take("resolver").map(|_| ())
    }

    fn login(&self) -> State {
        let name = channel::name();
        match self.login_item("status").as_deref() {
            Ok("on") => State::new(true, format!("{name} starts when you log in.")),
            Ok("blocked") => State::new(false, format!("{name} doesn't start when you log in.")).but(Some("It's turned off in System Settings > General > Login Items. Turn it on there.".into())),
            Ok(_) => State::new(false, format!("{name} doesn't start when you log in.")),
            Err(e) => State::new(false, format!("{name} doesn't start when you log in.")).but(Some(e.clone())),
        }
    }

    /// Only the app itself can do this, so it's asked to.
    fn login_item(&self, what: &str) -> Result<String, String> {
        let app = if self.mac.is_real() { self.exe.with_file_name("Firdock") } else { self.mac.at("/Applications/Firdock.app/Contents/MacOS/Firdock") };
        // Next to a `firdock` that was built by hand there's no app, and macOS would take `firdock` itself for it.
        if !app.ancestors().any(|f| f.extension().is_some_and(|e| e == "app")) || !app.exists() {
            return Err("Only the app can start when you log in, and this command doesn't belong to one.".into());
        }
        self.mac.run(&app, &["--login-item", what])
    }
}

/// Links the commands again if the app has moved since they were made.
pub fn refresh(p: &Paths) {
    if Path::new(&p.home).join("bin").join(channel::context()).is_symlink() {
        let _ = Setup::new(p).and_then(|s| s.settled().and_then(|_| s.link_commands()));
    }
}

/// Asks a yes or no question. Enter takes the answer in capitals.
pub fn yes(question: &str, default: bool) -> Result<bool, String> {
    loop {
        print!("{question} [{}] ", if default { "Y/n" } else { "y/N" });
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            println!();
            return Err("stopped, because there was no answer".into());
        }
        match line.trim().to_lowercase().as_str() {
            "" => return Ok(default),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => println!("Please answer y or n."),
        }
    }
}

fn questions(s: &mut Setup) -> Result<(), String> {
    let name = channel::name();
    println!("This gets your Mac ready for {name}. Nothing changes without a yes, and `{} setup --undo` puts it all back.\n", channel::context());
    if ask(s.p, "status").is_none() && yes(&format!("Start {name} now?"), true)? {
        crate::start(s.p)?;
    }
    for (step, _) in STEPS {
        let state = s.state(step);
        println!("\n{}", state.says);
        if state.on {
            say_problem(&state);
            continue;
        }
        let bin = format!("adds a line to {}", profile::place(&s.mac, "x").map_or("your shell's startup file".into(), |p| s.mac.short(&p.0)));
        let (question, default) = match step {
            Step::Context => (format!("Add one for {name}? The current one stays as it is."), true),
            Step::Current => (format!("Let plain docker go to {name}?"), state.other.is_none()),
            Step::Path => (format!("Let new terminal windows know {}? This {bin}.", channel::context()), true),
            Step::Ssh => (format!("Let ssh, rsync and editors reach your Linux machines? This adds a line to {}.", s.ssh_file()), true),
            Step::Socket => (format!("Lead them to {name}? This adds a link there, which needs an administrator's password."), state.other.is_none()),
            Step::Domains => (format!("Lead them to your containers? This adds {}, which needs an administrator's password.", s.resolver().display()), true),
            Step::Https => (format!("Let browsers trust {name}'s certificate, which is good for {SUFFIX} only? macOS asks for your password."), s.domains().on),
            Step::Login => (format!("Start {name} when you log in?"), false),
        };
        if yes(&question, default)? {
            match s.on(step) {
                Ok(()) => {
                    let state = s.state(step);
                    println!("{} {}", if state.on { "Done." } else { "That didn't work." }, state.says);
                    say_problem(&state);
                }
                Err(e) => println!("That didn't work: {e}"),
            }
        }
    }
    println!("\nThat's it. `{} setup --status` shows how things are.", channel::context());
    Ok(())
}

fn say_problem(state: &State) {
    if let Some(p) = &state.problem {
        println!("  Note: {p}");
    }
}

/// How every step is, a line each. For `firdock report`.
pub fn overview(p: &Paths) -> String {
    let s = match Setup::new(p) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let line = |(step, name): &(Step, &str)| {
        let state = s.state(*step);
        format!("{name}: {} {}\n", state.says, state.problem.unwrap_or_default())
    };
    STEPS.iter().map(line).collect()
}

/// Takes back everything the setup has done, for `firdock uninstall`.
pub fn undo_all(p: &Paths) -> Result<(), String> {
    let mut s = Setup::new(p)?;
    // The later ones build on the earlier.
    for (step, _) in STEPS.iter().rev() {
        if s.undoable(*step) {
            s.undo(*step).map_err(|e| format!("{}: {e}", name(*step)))?;
            println!("{}", s.state(*step).says);
        }
    }
    Ok(())
}

pub fn command(p: &Paths, args: &[String]) -> Result<(), String> {
    let (mut json, mut status, mut undo, mut all, mut steps) = (false, false, false, false, Vec::new());
    for a in args {
        match a.as_str() {
            "--json" => json = true,
            "--status" => status = true,
            "--undo" => undo = true,
            "--yes" | "-y" => all = true,
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(());
            }
            other => match STEPS.iter().find(|(_, n)| *n == other) {
                Some((s, _)) => steps.push(*s),
                None => return Err(format!("unknown step or option {other}\n\n{USAGE}")),
            },
        }
    }
    let mut s = Setup::new(p)?;
    // The app and a terminal may both be at it.
    let lock = std::fs::File::create(format!("{}/run/setup.lock", p.home)).map_err(|e| e.to_string())?;
    if !status {
        lock.lock().map_err(|e| e.to_string())?;
        s.record = Record::load(&p.home);
    }
    if steps.is_empty() {
        if !status && !undo && !all {
            if s.mac.terminal {
                return questions(&mut s);
            }
            // Nobody to ask, so only what changes nothing else.
            steps.push(Step::Context);
        } else {
            steps = STEPS.iter().map(|(s, _)| *s).filter(|x| !undo || s.undoable(*x)).collect();
        }
    }
    if undo {
        // The other way round, because the later ones build on the earlier.
        steps.sort_by_key(|x| std::cmp::Reverse(*x as u8));
    }
    let mut failed = Vec::new();
    for step in steps {
        let done = if status { Ok(()) } else if undo { s.undo(step) } else { s.on(step) };
        let state = s.state(step);
        // What counts is how it is afterwards, not that nothing complained.
        let error = done.err().or_else(|| (!status && state.on == undo).then(|| state.problem.clone().unwrap_or(format!("That had no effect. {}", state.says))));
        if json {
            let mut line = state.json(step);
            if let Some(e) = &error {
                line["error"] = json!(e);
            }
            println!("{line}");
        } else if status {
            println!("{:8} {:4} {}", name(step), if state.on { "on" } else { "off" }, state.says);
            say_problem(&state);
        } else if let Some(e) = &error {
            eprintln!("{}: {e}", name(step));
        } else {
            println!("{}", state.says);
            say_problem(&state);
        }
        failed.extend(error.map(|_| name(step)));
    }
    if !failed.is_empty() {
        return Err(format!("not done: {}", failed.join(", ")));
    }
    if undo && !json && !s.bin().exists() && s.record.is_empty() {
        println!("Your Mac is as it was before the setup. Your containers are still in {}.", p.home);
    }
    Ok(())
}
