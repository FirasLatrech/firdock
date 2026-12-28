// `firdock report`: one text file with what somebody needs to help with a problem. It's sent nowhere: its user reads
// it and passes it on. So it says little that's private, and what the logs say of that is blacked out.
use crate::settings::{word, Settings};
use crate::{ask, channel, log, setup, Paths};
use serde_json::Value;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

const USAGE: &str = "Usage: firdock report [file]

Writes down how Firdock is, its settings and the end of its logs, for someone who helps you with a problem. Nothing is
sent anywhere. Read the file before you pass it on: names of your containers and folders can be in it.
";
const LINES: usize = 400;
/// Older crashes have nothing to do with what's wrong now.
const LATELY: Duration = Duration::from_secs(14 * 86400);
const CRASHES: usize = 3;
const CRASH_LINES: usize = 120;
/// What follows one of these is nobody's business.
const SECRETS: [&str; 8] = ["password", "passwd", "secret", "token", "authorization", "api_key", "apikey", "private_key"];

fn says(program: &str, args: &[&str]) -> String {
    let out = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().replace('\n', ", ")).unwrap_or_default()
}

fn end_of(path: &str) -> String {
    let text = std::fs::read(path).map(|t| String::from_utf8_lossy(&t).into_owned()).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(LINES)..].join("\n")
}

/// The latest reports that macOS has written about crashes of ours.
fn crashes(home: &str) -> Vec<PathBuf> {
    let folder = Path::new(home).join("Library/Logs/DiagnosticReports");
    let mut all: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().to_lowercase().starts_with("firdock"))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f.path())))
        .filter(|(t, _)| t.elapsed().is_ok_and(|t| t < LATELY))
        .collect();
    all.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    all.into_iter().take(CRASHES).map(|(_, f)| f).collect()
}

/// Leaves out what the reader needn't know: the user's name, addresses of people, and anything that opens a door.
fn blacked_out(text: &str, home: &str, user: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.replace(home, "~").lines() {
        let low = line.to_ascii_lowercase();
        let secret = SECRETS.iter().filter_map(|s| Some(low.find(s)? + s.len())).min();
        let kept = match secret.filter(|at| line.is_char_boundary(*at) && low[*at..].contains(['=', ':', ' '])) {
            Some(at) => format!("{} [left out]", &line[..at]),
            None => line.to_string(),
        };
        let words = kept.split_inclusive([' ', '"', '\'', ',', '<', '>', '(', ')']).map(|w| private(w, user));
        out.extend(words);
        out.push('\n');
    }
    out
}

fn private(word: &str, user: &str) -> String {
    let end = word.len() - word.chars().last().filter(|c| " \"',<>()".contains(*c)).map_or(0, char::len_utf8);
    let (bare, rest) = word.split_at(end);
    // http://name:password@host
    if let Some((scheme, after)) = bare.split_once("://") {
        let host = after.split('/').next().unwrap_or_default();
        if let Some((_, at)) = host.rsplit_once('@') {
            return format!("{scheme}://[left out]@{at}{}{rest}", &after[host.len()..]);
        }
    }
    let person = bare.split_once('@').is_some_and(|(name, host)| !name.is_empty() && !name.contains('/') && host.contains('.') && !host.contains('@') && !host.starts_with("sha256"));
    if person {
        return format!("[left out]{rest}");
    }
    let is_user = user.len() > 2 && bare.split(['/', ':', '=']).any(|p| p == user);
    if is_user { word.replace(user, "[user]") } else { word.to_string() }
}

fn write_all(p: &Paths) -> String {
    let mut t = String::new();
    let title = |t: &mut String, name: &str| t.push_str(&format!("\n== {name}\n"));
    let _ = writeln!(t, "{} {}, {}", channel::name(), env!("CARGO_PKG_VERSION"), log::now("%Y-%m-%d %H:%M:%S %z"));
    let _ = writeln!(t, "macOS {}, {}", says("/usr/bin/sw_vers", &["-productVersion"]), says("/usr/sbin/sysctl", &["-n", "hw.model", "machdep.cpu.brand_string", "hw.ncpu", "hw.memsize"]));
    let _ = writeln!(t, "VM image {}: {}", Path::new(&p.rootfs).parent().unwrap_or(Path::new("")).display(), crate::home::check_image(p).err().unwrap_or("whole".into()));

    title(&mut t, "status");
    t += &ask(p, "status").unwrap_or_else(|| format!("stopped\n{}\n", log::ended_with(&p.daemon_log, 0).map(|(time, e)| format!("ended by itself at {time}: {e}")).unwrap_or_default()));
    let state: Value = ask(p, "state").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    for k in ["docker", "asleep", "refused", "settings", "k8s", "images", "volumes", "networks"].iter().filter(|k| !state[**k].is_null()) {
        let _ = writeln!(t, "{k}: {}", state[*k]);
    }
    for k in ["machines", "domains"] {
        let count = state[k].as_array().map(Vec::len).or(state[k].as_object().map(|o| o.len()));
        t.extend(count.map(|n| format!("{k}: {n}\n")));
    }

    title(&mut t, "settings");
    let s = Settings::load(&p.home);
    for x in s.list().as_array().into_iter().flatten().filter(|x| !x["source"].is_null()) {
        let _ = writeln!(t, "{}: {} (from {})", x["name"].as_str().unwrap_or_default(), word(&x["value"]), x["source"].as_str().unwrap_or_default());
    }
    t.extend(s.problems.iter().map(|e| format!("{e}\n")));
    let (docker, own) = crate::daemon_json::current(p);
    if own {
        let _ = writeln!(t, "Docker's own:\n{}", docker.trim_end());
    }

    title(&mut t, "disk");
    t += &says("/bin/df", &["-h", &p.home]).replace(", ", "\n");
    if let Ok(m) = std::fs::metadata(&p.data) {
        use std::os::unix::fs::MetadataExt;
        let _ = writeln!(t, "\nThe VM's disk may get {} GiB big and takes {:.1} GB", m.len() >> 30, m.blocks() as f64 * 512. / 1e9);
    }

    title(&mut t, "setup");
    t += &setup::overview(p);
    for path in [log::old(&p.daemon_log), p.daemon_log.clone(), log::old(&p.console_log), p.console_log.clone()].iter().filter(|f| Path::new(f).exists()) {
        title(&mut t, path);
        t += &end_of(path);
    }
    for f in crashes(&channel::user_home()) {
        title(&mut t, &f.display().to_string());
        t += &std::fs::read_to_string(&f).unwrap_or_default().lines().take(CRASH_LINES).collect::<Vec<_>>().join("\n");
    }
    t
}

pub fn command(p: &Paths, args: &[String]) -> Result<(), String> {
    let file = match args {
        [] => Path::new(&channel::user_home()).join(format!("{}-report-{}.txt", channel::context(), log::now("%Y-%m-%d-%H%M%S"))),
        [f] if !f.starts_with('-') => PathBuf::from(f),
        _ => {
            print!("{USAGE}");
            return Ok(());
        }
    };
    let text = blacked_out(&write_all(p), &channel::user_home(), &std::env::var("USER").unwrap_or_default());
    use std::os::unix::fs::OpenOptionsExt;
    // Never over a file that's there already.
    let new = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file);
    new.and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes())).map_err(|e| format!("{}: {}", file.display(), crate::home::reason(&e)))?;
    println!("{}\nNothing was sent anywhere. Read it before you pass it on: names of your containers and folders can be in it.", file.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_things_are_left_out() {
        let clean = |s: &str| blacked_out(s, "/Users/ada", "ada").trim_end().to_string();
        assert_eq!(clean("/Users/ada/work/x: no such file"), "~/work/x: no such file");
        assert_eq!(clean("proxy http://ada:hunter2@proxy.corp:3128/a b"), "proxy http://[left out]@proxy.corp:3128/a b");
        assert_eq!(clean("env POSTGRES_PASSWORD=hunter2 x"), "env POSTGRES_PASSWORD [left out]");
        assert_eq!(clean("Authorization: Bearer abc"), "Authorization [left out]");
        assert_eq!(clean("\"registryToken\": \"abc\""), "\"registryToken [left out]");
        assert_eq!(clean("mail from ada.l@example.com, thanks"), "mail from [left out], thanks");
        assert_eq!(clean("owner ada (501) user=ada, adapter"), "owner [user] (501) user=[user], adapter");
        // What helps stays.
        for same in ["VM started in 210 ms", "nginx@sha256:0123 pulled", "forward open: tcp 127.0.0.1:8080 -> tcp 127.0.0.1:8080", "é → 日本語", "https://registry-1.docker.io/v2/"] {
            assert_eq!(clean(same), same);
        }
    }

    #[test]
    fn a_long_log_is_cut_at_its_beginning() {
        let path = std::env::temp_dir().join(format!("firdock-report-{}.log", std::process::id())).display().to_string();
        std::fs::write(&path, (0..1000).map(|n| format!("{n}\n")).collect::<String>()).unwrap();
        let end = end_of(&path);
        assert!(end.starts_with("600\n") && end.ends_with("\n999"));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(end_of(&path), "");
    }
}
