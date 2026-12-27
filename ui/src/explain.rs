//! Errors in plain words: what went wrong and what to do about it, in a sentence or two. What Docker, the VM or
//! macOS really said is kept for whoever wants to see it.

#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub short: String,
    /// The original, when the short form leaves something out.
    pub details: Option<String>,
}

const LONGEST: usize = 160;

/// What stands between two marks in a text.
fn between<'a>(text: &'a str, from: &str, to: &str) -> Option<&'a str> {
    let rest = &text[text.find(from)? + from.len()..];
    Some(rest[..rest.find(to).unwrap_or(rest.len())].trim())
}

pub fn explain(raw: &str) -> Said {
    let raw = raw.trim();
    let low = raw.to_lowercase();
    let has = |s: &str| low.contains(s);
    let short = if has(" is already in use on this mac, by ") {
        let port = between(raw, "port ", " ").unwrap_or_default();
        let who = between(raw, "on this Mac, by ", ", so the container").unwrap_or("another program");
        format!("Port {port} is already in use, by {who}. End that program, or publish another port.")
    } else if has("port is already allocated") || has("address already in use") || has("ports are not available") {
        let port = between(raw, "0.0.0.0:", " ").or(between(raw, "127.0.0.1:", " ")).or(between(raw, "[::]:", " ")).map(|p| p.trim_end_matches(|c: char| !c.is_ascii_digit()));
        match port.filter(|p| !p.is_empty()) {
            Some(p) => format!("Port {p} is already in use. Stop what's using it, or publish another port."),
            None => "A port it needs is already in use. Stop what's using it, or publish another one.".into(),
        }
    } else if has("image is being used by") || has("image has dependent child") {
        "A container still uses this image. Delete that container first.".into()
    } else if has("referenced in multiple repositories") {
        "This image has several tags. Delete them one by one, or delete it with all its tags.".into()
    } else if has("volume is in use") {
        "A container still uses this volume. Delete that container first.".into()
    } else if has("has active endpoints") {
        "Containers are still connected to this network. Disconnect or delete them first.".into()
    } else if has("fully subnetted") || has("non-overlapping ipv4") {
        "Docker has no free subnet left. Enter one yourself, like 10.50.0.0/24, or delete networks you don't need.".into()
    } else if has("pool overlaps") {
        "Another network already uses these addresses. Enter a different subnet.".into()
    } else if has("already exists in network") {
        "It's on this network already.".into()
    } else if has("sharing network namespace") || has("private (none) mode") {
        "This container uses the network of the VM or of another container, so it can't join others.".into()
    } else if has("no such container") || has("no such image") || has("no such volume") || has("no such exec") || has("container not found") {
        "It isn't there any more.".into()
    } else if has("is already in progress") {
        "It's being deleted already.".into()
    } else if has("bind source path does not exist") {
        format!("The folder {} doesn't exist on your Mac.", between(raw, "bind source path does not exist:", "\n").unwrap_or("it needs"))
    } else if has("executable file not found") || has("command that was not found") || has("executable file `") {
        "The program it should run isn't in the container.".into()
    } else if has("doesn't exist on the filesystem") || has("was not found in path") || has("no viable candidates found in path") {
        "Firdock's own command line tool is missing. Install Firdock again.".into()
    } else if has("no space left on device") {
        "The disk is full. Delete images, volumes or files you don't need, then try again.".into()
    } else if has("toomanyrequests") || has("rate limit") {
        "Docker Hub's limit for downloads is reached. Sign in to Docker Hub, or wait a few hours.".into()
    } else if has("pull access denied") || has("repository does not exist") {
        "There's no such image, or it's private and you have to sign in first.".into()
    } else if has("no such host") || has("network is unreachable") || has("i/o timeout") || has("tls handshake timeout") {
        "The network isn't answering. Check the Mac's internet connection.".into()
    } else if has("cannot allocate memory") || has("out of memory") {
        "There isn't enough memory. Stop something, or give Firdock more memory.".into()
    } else if has("permission denied") {
        "The Mac or the container doesn't allow that.".into()
    } else if has("not a directory") {
        "That's a file, not a folder.".into()
    } else if has("no such file or directory") {
        "It isn't there any more.".into()
    } else {
        plain(raw)
    };
    let same = short.trim_end_matches('.').eq_ignore_ascii_case(raw.trim_end_matches('.'));
    let details = (!same && !raw.is_empty()).then(|| raw.to_string());
    Said { short, details }
}

/// An error nobody has thought of yet: its last and most telling part, as a sentence that isn't too long.
fn plain(raw: &str) -> String {
    let line = raw.lines().find(|l| !l.trim().is_empty()).unwrap_or("Something went wrong").trim();
    let line = line.strip_prefix("Error response from daemon: ").or(line.strip_prefix("Error: ")).unwrap_or(line);
    // "failed to create task: failed to create shim: OCI runtime create failed: the reason": the reason comes last.
    let line = if line.chars().count() > LONGEST { line.rsplit_once(": ").map(|(_, last)| last).filter(|l| l.chars().count() > 12).unwrap_or(line) } else { line };
    let mut out: String = line.chars().take(LONGEST).collect();
    if out.len() < line.len() {
        out = out.trim_end().to_string() + "…";
    } else if !out.ends_with(['.', '!', '?', '…', ')']) {
        out.push('.');
    }
    let mut c = out.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_errors_say_what_to_do() {
        for (raw, want) in [
            ("driver failed programming external connectivity on endpoint web (ab12): Bind for 0.0.0.0:8080 failed: port is already allocated", "Port 8080 is already in use"),
            ("conflict: unable to delete e7642ac3e515 (cannot be forced) - image is being used by running container f983ccbc5ce6", "A container still uses this image"),
            ("port 8080 is already in use on this Mac, by python3 (process 812), so the container can't have it (bind: address already in use). End that program", "Port 8080 is already in use, by python3 (process 812). End"),
            ("remove shop_db-data: volume is in use - [0123]", "A container still uses this volume"),
            ("invalid pool request: Pool overlaps with other one on this address space", "Another network already uses these addresses"),
            ("all predefined address pools have been fully subnetted", "Docker has no free subnet left"),
            ("invalid mount config for type \"bind\": bind source path does not exist: /Users/me/x", "The folder /Users/me/x doesn't exist on your Mac"),
            ("Unable to spawn /x/firdock because:\nNo viable candidates found in PATH \"/usr/local/bin:/usr/bin\"", "Firdock's own command line tool is missing"),
        ] {
            let said = explain(raw);
            assert!(said.short.starts_with(want), "{}", said.short);
            assert!(said.short.len() <= LONGEST && said.details.as_deref() == Some(raw));
        }
    }

    #[test]
    fn other_errors_are_short_and_keep_the_reason() {
        let same = explain("the container isn't running");
        assert_eq!((same.short.as_str(), same.details), ("The container isn't running.", None));
        assert_eq!(explain("Firdock isn't running.").details, None);
        let long = format!("failed to create task: {}: OCI runtime create failed: the flux compensator is off", "x".repeat(300));
        assert_eq!(explain(&long).short, "The flux compensator is off.");
        let endless = explain(&"é".repeat(5000));
        assert!(endless.short.chars().count() <= LONGEST + 1 && endless.short.ends_with('…') && endless.details.is_some());
        assert_eq!(explain("").short, "Something went wrong.");
    }
}
