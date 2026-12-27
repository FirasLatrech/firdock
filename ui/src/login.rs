//! The logins that the docker command has saved, for registries that want one. They're only looked up once a
//! registry has refused, because fetching one from the keychain can make macOS ask the user. Nothing here is
//! kept, shown or written down.
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What Docker Hub's login is saved under.
const HUB: &str = "https://index.docker.io/v1/";

/// Docker's folder with its settings. A script that uses the app has to name one, so it can't reach the user's own.
fn folder() -> Option<PathBuf> {
    let named = std::env::var_os("DOCKER_CONFIG").map(PathBuf::from);
    named.or_else(|| (!cfg!(feature = "drive")).then(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".docker")))
}

/// The login for a registry as Docker's requests take it, if the user has logged in there.
pub fn find(registry: &str) -> Option<String> {
    find_in(&folder()?, registry, &crate::compose::program_folders())
}

fn find_in(folder: &Path, registry: &str, programs: &[PathBuf]) -> Option<String> {
    let config: Value = serde_json::from_slice(&std::fs::read(folder.join("config.json")).ok()?).ok()?;
    let key = if registry == "docker.io" { HUB } else { registry };
    let saved = config["auths"].as_object().and_then(|a| a.iter().find(|(k, _)| same(k, key)));
    let helper = config["credHelpers"][key].as_str();
    let auth = match (helper, saved) {
        (Some(h), _) => ask_helper(h, key, programs)?,
        // Without a mark that there's a login, there's no reason to open the keychain.
        (None, None) => return None,
        (None, Some((name, entry))) => match (config["credsStore"].as_str(), entry["auth"].as_str().filter(|a| !a.is_empty())) {
            (_, Some(packed)) => {
                let text = String::from_utf8(decode(packed)?).ok()?;
                let (user, password) = text.split_once(':')?;
                json!({"username": user, "password": password.trim_end_matches('\0')})
            }
            (_, None) if entry["identitytoken"].is_string() => json!({"identitytoken": entry["identitytoken"]}),
            (Some(store), None) => ask_helper(store, name, programs)?,
            (None, None) => return None,
        },
    };
    let mut auth = auth;
    auth["serveraddress"] = json!(key);
    Some(encode(auth.to_string().as_bytes()))
}

/// Logins are saved with or without what goes around a registry's name.
fn same(a: &str, b: &str) -> bool {
    fn bare(s: &str) -> &str {
        s.trim_start_matches("https://").trim_start_matches("http://").split('/').next().unwrap_or("")
    }
    bare(a) == bare(b)
}

/// Asks the program that keeps the logins, like `docker-credential-osxkeychain`.
fn ask_helper(name: &str, registry: &str, programs: &[PathBuf]) -> Option<Value> {
    let program = programs.iter().map(|p| p.join(format!("docker-credential-{name}"))).find(|p| p.exists())?;
    let mut child = Command::new(program).arg("get").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    child.stdin.take()?.write_all(registry.as_bytes()).ok()?;
    let out = child.wait_with_output().ok()?;
    let found: Value = serde_json::from_slice(&out.stdout).ok()?;
    let (user, secret) = (found["Username"].as_str()?, found["Secret"].as_str()?);
    // Some registries give out a token in place of a password, and say so with this name.
    Some(if user == "<token>" { json!({"identitytoken": secret}) } else { json!({"username": user, "password": secret}) })
}

const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64 as it goes into a header.
fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = c.iter().fold(0u32, |n, b| n << 8 | *b as u32) << (8 * (3 - c.len()));
        for i in 0..4 {
            out.push(if i <= c.len() { LETTERS[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// Base64 of either kind.
fn decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut n, mut bits) = (0u32, 0);
    for b in text.trim().trim_end_matches('=').bytes() {
        let b = match b {
            b'+' => b'-',
            b'/' => b'_',
            b => b,
        };
        n = n << 6 | LETTERS.iter().position(|l| *l == b)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn read(header: &str) -> Value {
        serde_json::from_slice(&decode(header).unwrap()).unwrap()
    }

    #[test]
    fn base64_goes_both_ways() {
        for (plain, packed) in [("", ""), ("a", "YQ=="), ("ab", "YWI="), ("abc", "YWJj"), ("me:p?ss>", "bWU6cD9zcz4=")] {
            assert_eq!((encode(plain.as_bytes()).as_str(), decode(packed).unwrap()), (packed, plain.as_bytes().to_vec()));
        }
        assert_eq!(decode("+/+/"), decode("-_-_"));
        assert_eq!(decode("ä"), None);
    }

    #[test]
    fn logins_are_found_where_docker_keeps_them() {
        let d = std::env::temp_dir().join(format!("firdock-login-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let config = |v: Value| std::fs::write(d.join("config.json"), v.to_string()).unwrap();
        let find = |registry: &str| find_in(&d, registry, &[d.clone()]);
        assert_eq!(find("ghcr.io"), None, "no settings at all");

        config(json!({"auths": {"ghcr.io": {"auth": "bWU6cDphc3M="}, "https://index.docker.io/v1/": {"auth": "aHViOmI="}}}));
        assert_eq!(read(&find("ghcr.io").unwrap()), json!({"username": "me", "password": "p:ass", "serveraddress": "ghcr.io"}));
        assert_eq!(read(&find("docker.io").unwrap())["username"], "hub");
        assert_eq!(find("quay.io"), None);

        // A keychain is only opened for a registry one has logged in to. This one notes each time it's asked.
        let helper = d.join("docker-credential-test");
        std::fs::write(&helper, format!("#!/bin/sh\nread r\necho \"$1 $r\" >> {}/asked\ncase $r in token.io) echo '{{\"Username\":\"<token>\",\"Secret\":\"t\"}}';; *) echo '{{\"Username\":\"u\",\"Secret\":\"s\"}}';; esac\n", d.display())).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        config(json!({"credsStore": "test", "auths": {"ghcr.io": {}, "token.io": {}}, "credHelpers": {"own.io": "test"}}));
        assert_eq!(find("quay.io"), None);
        assert!(!d.join("asked").exists());
        assert_eq!(read(&find("ghcr.io").unwrap()), json!({"username": "u", "password": "s", "serveraddress": "ghcr.io"}));
        assert_eq!(read(&find("token.io").unwrap()), json!({"identitytoken": "t", "serveraddress": "token.io"}));
        assert!(find("own.io").is_some());
        assert_eq!(std::fs::read_to_string(d.join("asked")).unwrap(), "get ghcr.io\nget token.io\nget own.io\n");
        config(json!({"credsStore": "gone", "auths": {"ghcr.io": {}}}));
        assert_eq!(find("ghcr.io"), None, "a helper that isn't there is no login");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
