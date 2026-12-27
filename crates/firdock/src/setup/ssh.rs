// The line in ~/.ssh/config that leads to our settings for ssh (crate::ssh), which know the Linux machines.
use super::{Setup, State};
use crate::{channel, machine};
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

/// How the line's explanation is found again.
fn note() -> String {
    format!("# {}'s Linux machines. To take this out: {} setup --undo ssh", channel::name(), channel::context())
}

fn starts_block(line: &str) -> bool {
    let word = line.trim_start().split(|c: char| c.is_whitespace() || c == '=').next().unwrap_or("");
    word.eq_ignore_ascii_case("host") || word.eq_ignore_ascii_case("match")
}

/// It has to come first, because after a `Host` it would only count for that one.
fn has_line(text: &str, line: &str) -> bool {
    text.lines().take_while(|l| !starts_block(l)).any(|l| l.trim() == line)
}

fn with_line(text: &str, line: &str) -> String {
    format!("{}\n{line}\n{}{text}", note(), if text.is_empty() { "" } else { "\n" })
}

fn without_line(text: &str, line: &str) -> String {
    let note = note();
    let ours = |l: &str| l.trim() == line || l.trim() == note;
    let (mut out, mut lines) = (String::with_capacity(text.len()), text.split_inclusive('\n').peekable());
    while let Some(l) = lines.next() {
        if !ours(l) {
            out += l;
        } else if l.trim() == line {
            // The empty line that came with it.
            lines.next_if(|l| l.trim().is_empty());
        }
    }
    out
}

impl Setup<'_> {
    fn ssh_line(&self) -> (PathBuf, String) {
        let ours = self.mac.short(&crate::ssh::folder(&self.p.home).join("config"));
        let ours = if ours.contains(' ') { format!("\"{}\"", ours.replacen('~', &self.mac.home, 1)) } else { ours };
        (PathBuf::from(&self.mac.home).join(".ssh/config"), format!("Include {ours}"))
    }

    pub(super) fn ssh(&self) -> State {
        let (file, line) = self.ssh_line();
        let on = fs::read_to_string(file).is_ok_and(|t| has_line(&t, &line)) && crate::ssh::is_ready(&self.p.home);
        let says = if on { format!("ssh and editors reach your Linux machines: ssh ubuntu@{}", channel::context()) } else { "ssh doesn't know your Linux machines.".into() };
        State::new(on, says)
    }

    pub(super) fn add_ssh(&mut self) -> Result<(), String> {
        self.settled()?;
        let machines = machine::call(self.p, json!({"op": "list"})).ok().and_then(|l| crate::ssh::names(&l)).unwrap_or_default();
        crate::ssh::make(&self.p.home, &machines).map_err(|e| format!("ssh's keys and settings can't be made: {e}"))?;
        let (file, line) = self.ssh_line();
        let text = match fs::read_to_string(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{} can't be read: {}", file.display(), super::mac::reason(&e))),
            text => text.unwrap_or_default(),
        };
        if has_line(&text, &line) {
            return Ok(());
        }
        let folder = PathBuf::from(&self.mac.home).join(".ssh");
        let made = !folder.exists();
        self.record.write(&self.mac, &file, &with_line(&text, &line), 0o600).map_err(|e| format!("{e}\nAdd this line at its top yourself: {line}"))?;
        if made {
            let _ = fs::set_permissions(folder, fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    pub(super) fn remove_ssh(&mut self) -> Result<(), String> {
        let (file, line) = self.ssh_line();
        let text = fs::read_to_string(&file).unwrap_or_default();
        let new = without_line(&text, &line);
        if new != text {
            self.mac.write(&file, &new, 0o600)?;
        }
        let _ = fs::remove_dir_all(crate::ssh::folder(&self.p.home));
        Ok(())
    }

    pub(super) fn ssh_file(&self) -> String {
        self.mac.short(&self.ssh_line().0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::mac::tests::fake;

    #[test]
    fn the_line_goes_first_and_leaves_no_trace() {
        let line = "Include ~/.firdock/ssh/config";
        for old in ["", "Host a\n  User b\n", "\n\n# mine\nInclude other\nHost *\n  Compression yes", "Host x\n  Include other"] {
            let new = with_line(old, line);
            assert!(new.starts_with(&format!("{}\n{line}\n", note())) && has_line(&new, line));
            assert_eq!(without_line(&new, line), old);
        }
        assert!(!has_line("Host x\n  Include ~/.firdock/ssh/config\n", line), "that's for x only");
        assert!(has_line("Compression yes\n Include ~/.firdock/ssh/config \nHost a\n", line), "added by hand");
        assert_eq!(without_line("Host a\n", line), "Host a\n");
        assert!(starts_block("  host a") && starts_block("MATCH all") && starts_block("Host=a") && !starts_block("HostName x"));
    }

    #[test]
    fn a_link_to_the_real_file_stays_one() {
        let mac = fake("ssh");
        let (home, real) = (PathBuf::from(&mac.home), mac.at("/home/dotfiles"));
        fs::create_dir_all(home.join(".ssh")).unwrap();
        fs::write(&real, "Host a\n").unwrap();
        std::os::unix::fs::symlink(&real, home.join(".ssh/config")).unwrap();
        mac.write(&home.join(".ssh/config"), &with_line("Host a\n", "Include x"), 0o600).unwrap();
        assert!(home.join(".ssh/config").is_symlink() && has_line(&fs::read_to_string(real).unwrap(), "Include x"));
    }
}
