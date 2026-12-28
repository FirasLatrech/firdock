// /var/run/docker.sock, where programs look for Docker that don't know about its contexts: Testcontainers, plugins of
// editors, scripts. It's a link to our socket. macOS empties that folder whenever it starts, so a job of the system
// makes the link anew each time, and does nothing else.
use super::docker::Docker;
use super::{quoted, Setup, State};
use crate::channel;
use serde_json::Value;
use std::path::{Path, PathBuf};

const USUAL: &str = "/var/run/docker.sock";

fn label() -> &'static str {
    if channel::stable() { "dev.firdock.socket" } else { "dev.firdock.dev.socket" }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;")
}

fn job(link: &str, to: &str) -> String {
    let words: String = ["/bin/ln", "-sfn", to, link].iter().map(|w| format!("<string>{}</string>", xml(w))).collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <!-- Leads programs that look for Docker at {USUAL} to {}. To undo: {} setup --undo socket -->\n\
         <plist version=\"1.0\"><dict><key>Label</key><string>{}</string>\
         <key>ProgramArguments</key><array>{words}</array><key>RunAtLoad</key><true/></dict></plist>\n",
        channel::name(),
        channel::context(),
        label()
    )
}

impl Setup<'_> {
    fn usual_socket(&self) -> PathBuf {
        self.mac.at(USUAL)
    }

    fn socket_job(&self) -> PathBuf {
        self.mac.at(&format!("/Library/LaunchDaemons/{}.plist", label()))
    }

    fn leads_to_us(&self) -> bool {
        std::fs::read_link(self.usual_socket()).is_ok_and(|to| to == Path::new(&self.p.docker_sock))
    }

    pub(super) fn socket(&self) -> State {
        let here = self.leads_to_us();
        if here && self.socket_job().exists() {
            return State::new(true, format!("Programs that look for Docker at {USUAL} find {}.", channel::name()));
        }
        let other = Docker::new(&self.mac).whom(Some("default")).filter(|_| !here);
        let says = match &other {
            Some(o) => format!("Programs that look for Docker at {USUAL} find {o}."),
            None if here => format!("Programs find {} at {USUAL} until your Mac starts again.", channel::name()),
            None => format!("Programs that look for Docker at {USUAL} find nothing."),
        };
        State { other, ..State::new(false, says) }
    }

    pub(super) fn add_socket(&mut self) -> Result<(), String> {
        let (link, file) = (self.usual_socket(), self.socket_job());
        let before = std::fs::read_link(&link).ok().map(|to| to.display().to_string());
        // Another engine may listen there itself. Its socket would be gone for good.
        if before.is_none() && link.symlink_metadata().is_ok() {
            return Err(format!("Another Docker has its own socket at {USUAL}. Stop that one first."));
        }
        if !self.leads_to_us() {
            self.record.take("socket")?;
            self.record.keep("socket", before.into())?;
        }
        let show = |p: &Path| quoted(&p.display().to_string());
        let text = job(&link.display().to_string(), &self.p.docker_sock);
        let script = format!(
            "/bin/mkdir -p {} && /usr/bin/printf %s {} > {file} && /bin/chmod 644 {file} && /bin/ln -sfn {} {}",
            show(file.parent().unwrap_or(&file)),
            quoted(&text),
            quoted(&self.p.docker_sock),
            show(&link),
            file = show(&file),
        );
        let why = format!("{} makes the link {USUAL}, where many programs look for Docker, now and whenever your Mac starts.", channel::name());
        self.mac.as_admin(&script, &why)
    }

    pub(super) fn remove_socket(&mut self) -> Result<(), String> {
        let (link, file) = (quoted(&self.usual_socket().display().to_string()), quoted(&self.socket_job().display().to_string()));
        // If it leads to someone else by now, that's how it stays.
        let back = match self.record.get("socket").and_then(Value::as_str) {
            _ if !self.leads_to_us() => String::new(),
            Some(to) => format!(" && /bin/ln -sfn {} {link}", quoted(to)),
            None => format!(" && /bin/rm -f {link}"),
        };
        if self.leads_to_us() || self.socket_job().exists() {
            self.mac.as_admin(&format!("/bin/rm -f {file}{back}"), &format!("{} takes back the link {USUAL}.", channel::name()))?;
        }
        self.record.take("socket").map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_is_one_that_macos_can_read() {
        let file = std::env::temp_dir().join(format!("firdock-job-{}.plist", std::process::id()));
        std::fs::write(&file, job("/var/run/docker.sock", "/Users/a & b/<x>/docker.sock")).unwrap();
        let out = std::process::Command::new("/usr/bin/plutil").args(["-extract", "ProgramArguments", "json", "-o", "-"]).arg(&file).output().unwrap();
        std::fs::remove_file(file).unwrap();
        let words: Vec<String> = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(words, ["/bin/ln", "-sfn", "/Users/a & b/<x>/docker.sock", "/var/run/docker.sock"]);
    }
}
