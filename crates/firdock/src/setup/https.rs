// Trust in Firdock's certificate, so that browsers open https://web.firdock.local without a warning.
//
// It's made inside the VM, which its key never leaves, and there's a new one after a reset. So what counts is
// whether macOS trusts this very certificate, by its fingerprint, and not one of the same name.
use super::{Setup, State};
use crate::{ask, channel, dns::SUFFIX};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TRUSTED: &str = "trusted";
const PATIENCE: Duration = Duration::from_secs(10);

/// The fingerprint by which macOS knows a certificate. An error if it's good for anything but Firdock's names:
/// whoever had the key of such a one could stand in for every site there is.
fn fingerprint(pem: &str) -> Result<String, String> {
    const UNREADABLE: &str = "Firdock's certificate can't be read.";
    let mut c = Command::new("/usr/bin/openssl");
    c.args(["x509", "-noout", "-fingerprint", "-sha1", "-text"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = c.spawn().map_err(|e| format!("openssl: {e}"))?;
    let _ = child.stdin.take().map(|mut i| i.write_all(pem.as_bytes()));
    let text = String::from_utf8_lossy(&child.wait_with_output().map_err(|e| e.to_string())?.stdout).into_owned();
    let id = text.lines().find_map(|l| l.split_once("Fingerprint=")).ok_or(UNREADABLE)?.1.replace(':', "").trim().to_uppercase();
    if !limited(&text) {
        return Err(format!("This certificate isn't limited to {SUFFIX}, so Firdock won't ask your Mac to trust it."));
    }
    Ok(id)
}

/// Whether the only names it may be used for are ours, in openssl's words.
fn limited(text: &str) -> bool {
    let allowed = text.split("Permitted:").nth(1).unwrap_or_default().lines().skip(1).map(str::trim).take_while(|l| !l.is_empty() && !l.ends_with(':'));
    allowed.eq([format!("DNS:{SUFFIX}")])
}

/// The fingerprints in macOS's list of what someone has decided to trust. Some are there never to be trusted.
fn trusted_in(plist: &str) -> Vec<String> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut lines = plist.lines().map(str::trim);
    while let Some(l) = lines.next() {
        let key = l.strip_prefix("<key>").and_then(|k| k.strip_suffix("</key>")).unwrap_or_default();
        if key.len() == 40 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
            out.push((key.to_uppercase(), true));
        } else if key == "kSecTrustSettingsResult" && lines.next() == Some("<integer>3</integer>") {
            if let Some(last) = out.last_mut() {
                last.1 = false;
            }
        }
    }
    out.into_iter().filter(|(_, yes)| *yes).map(|(id, _)| id).collect()
}

impl Setup<'_> {
    fn security(&self, args: &[&str]) -> Result<String, String> {
        self.mac.run(&self.mac.at("/usr/bin/security"), args)
    }

    fn keychain(&self) -> String {
        format!("{}/Library/Keychains/login.keychain-db", self.mac.home)
    }

    /// What this user or the whole Mac trusts. Reading it asks for nothing.
    fn trusted(&self) -> Vec<String> {
        let file = std::env::temp_dir().join(format!("firdock-trust-{}.plist", std::process::id()));
        let to = file.display().to_string();
        let mut out = Vec::new();
        for args in [&["trust-settings-export", &to][..], &["trust-settings-export", "-d", &to]] {
            // It fails when there's nothing in the list.
            if self.security(args).is_ok() {
                out.extend(trusted_in(&std::fs::read_to_string(&file).unwrap_or_default()));
            }
            let _ = std::fs::remove_file(&file);
        }
        out
    }

    pub(super) fn https(&self) -> State {
        let warns = |s: &str| State::new(false, format!("Browsers warn about https://web.{SUFFIX}.{s}"));
        let before = self.record.list(TRUSTED);
        // Without starting the VM, what was trusted last is what there is to go by.
        let live = self.vm().and_then(|_| ask(self.p, "ca")).filter(|c| !c.trim().is_empty());
        let Some(pem) = live.or(before.last().cloned()) else { return warns("") };
        match fingerprint(&pem) {
            Err(e) => warns("").but(Some(e)),
            Ok(id) if self.trusted().contains(&id) => State::new(true, format!("Your Mac trusts {}'s certificate, which is good for {SUFFIX} only.", channel::name())),
            Ok(_) if !before.is_empty() => warns(" Your Mac trusts an older certificate, from before the last reset."),
            Ok(_) => warns(""),
        }
    }

    pub(super) fn trust(&mut self) -> Result<(), String> {
        let name = channel::name();
        if ask(self.p, "status").is_none() {
            return Err(format!("Start {name} first. Its certificate is made in there."));
        }
        let begin = Instant::now();
        let pem = loop {
            match ask(self.p, "ca").filter(|c| c.contains("BEGIN CERTIFICATE")) {
                Some(pem) => break pem,
                None if begin.elapsed() > PATIENCE => return Err(format!("{name} has no certificate yet. Try again in a moment.")),
                None => std::thread::sleep(Duration::from_millis(200)),
            }
        };
        let id = fingerprint(&pem)?;
        if self.trusted().contains(&id) {
            return Ok(());
        }
        self.record.add(TRUSTED, &pem)?;
        let (file, keychain) = (self.certificate_file(&pem)?, self.keychain());
        let done = self.security(&["add-trusted-cert", "-r", "trustRoot", "-p", "ssl", "-p", "basic", "-k", &keychain, &file]);
        let _ = std::fs::remove_file(&file);
        done.map(|_| ()).map_err(|e| {
            // It puts the certificate in the keychain before it asks.
            let _ = self.security(&["delete-certificate", "-Z", &id, &keychain]);
            let _ = self.record.drop(TRUSTED, &pem);
            format!("Your Mac didn't take the certificate: {e}")
        })
    }

    fn certificate_file(&self, pem: &str) -> Result<String, String> {
        let file = format!("{}/run/ca-{}.pem", self.p.home, std::process::id());
        std::fs::write(&file, pem).map_err(|e| format!("{file}: {}", super::mac::reason(&e)))?;
        Ok(file)
    }

    /// Every certificate that was trusted for Firdock, also those from before a reset.
    pub(super) fn distrust(&mut self) -> Result<(), String> {
        let mut all = self.record.list(TRUSTED);
        // Someone may have done it by hand.
        if all.is_empty() {
            all.extend(self.vm().and_then(|_| ask(self.p, "ca")));
        }
        let trusted = self.trusted();
        for pem in all {
            let id = fingerprint(&pem)?;
            if trusted.contains(&id) {
                let file = self.certificate_file(&pem)?;
                let done = self.security(&["remove-trusted-cert", &file]);
                let _ = std::fs::remove_file(&file);
                done.map_err(|e| format!("Your Mac still trusts the certificate: {e}"))?;
            }
            let _ = self.security(&["delete-certificate", "-Z", &id, &self.keychain()]);
            self.record.drop(TRUSTED, &pem)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // An RSA key's text may contain anything, so only what openssl prints around it matters here.
    const TEXT: &str = "        X509v3 extensions:\n            X509v3 Name Constraints: critical\n                Permitted:\n                  DNS:firdock.local\n                Excluded:\n                  IP:0.0.0.0/0.0.0.0\n            X509v3 Key Usage:\n";

    #[test]
    fn only_a_certificate_for_our_names_is_good_enough() {
        assert!(limited(TEXT));
        assert!(limited(&TEXT.replace("                Excluded:\n                  IP:0.0.0.0/0.0.0.0\n", "")));
        assert!(!limited(&TEXT.replace("DNS:firdock.local\n", "DNS:firdock.local\n                  DNS:com\n")));
        assert!(!limited(&TEXT.replace("firdock.local", "local")));
        assert!(!limited("        X509v3 extensions:\n            X509v3 Basic Constraints:\n                CA:TRUE\n") && !limited(""));
        assert!(fingerprint("not a certificate").is_err());
    }

    #[test]
    fn the_list_of_trust_is_read_by_fingerprint() {
        // From `security trust-settings-export`, macOS 26.
        let entry = |id: &str, result: &str| format!("\t\t<key>{id}</key>\n\t\t<dict>\n\t\t\t<key>issuerName</key>\n\t\t\t<data>\n\t\t\tMGYx\n\t\t\t</data>\n\t\t\t<key>trustSettings</key>\n\t\t\t<array>\n\t\t\t\t<dict>\n\t\t\t\t\t<key>kSecTrustSettingsPolicyName</key>\n\t\t\t\t\t<string>sslServer</string>\n{result}\t\t\t\t</dict>\n\t\t\t</array>\n\t\t</dict>\n");
        let result = |n: u8| format!("\t\t\t\t\t<key>kSecTrustSettingsResult</key>\n\t\t\t\t\t<integer>{n}</integer>\n");
        let (a, b, c) = ("31531EF6F422BB685C0E7F26A67540EE13EA2FA5", "F8C4E215B32D4D614E6292B02DA763BDA3F81395", "A9451C10FDAF2E197F1322C2F338D07600E8CD7D");
        let plist = format!("<plist version=\"1.0\">\n<dict>\n\t<key>trustList</key>\n\t<dict>\n{}{}{}\t</dict>\n</dict>\n</plist>\n", entry(a, &result(1)), entry(b, &result(3)), entry(c, ""));
        assert_eq!(trusted_in(&plist), [a, c]);
        assert!(trusted_in("").is_empty());
    }
}
