// Which docker command is used: the one that's installed, and Firdock's own when there is none. The same goes for
// the parts it finds in folders of its own, `docker compose` and `docker buildx`.
use super::docker::Docker;
use super::mac::Mac;
use std::path::{Path, PathBuf};

pub const PLUGINS: [&str; 2] = ["docker-compose", "docker-buildx"];
/// An app opened from the Dock doesn't have the PATH of a terminal, so it looks where docker is usually installed.
const USUAL: [&str; 4] = ["/opt/homebrew/bin", "/usr/local/bin", "/Applications/OrbStack.app/Contents/MacOS/xbin", "/Applications/Docker.app/Contents/Resources/bin"];
const PLUGIN_FOLDERS: [&str; 4] = ["/usr/local/lib/docker/cli-plugins", "/usr/local/libexec/docker/cli-plugins", "/usr/lib/docker/cli-plugins", "/usr/libexec/docker/cli-plugins"];
/// docker doesn't look here by itself.
const HOMEBREW_PLUGINS: &str = "/opt/homebrew/lib/docker/cli-plugins";

fn runs(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The first folder of a PATH that has this command.
pub fn which(name: &str, path: &str) -> Option<PathBuf> {
    path.split(':').filter(|f| f.starts_with('/')).map(|f| Path::new(f).join(name)).find(|f| runs(f))
}

/// The commands that came with the app.
pub fn own(exe: &Path, name: &str) -> Option<PathBuf> {
    Some(exe.parent()?.parent()?.join("Resources/bin").join(name)).filter(|f| runs(f))
}

/// The docker command that Firdock runs itself.
pub fn docker(exe: &Path) -> Option<PathBuf> {
    which("docker", &std::env::var("PATH").unwrap_or_default()).or_else(|| which("docker", &USUAL.join(":"))).or_else(|| own(exe, "docker"))
}

/// What `docker compose` runs now. None if there's nothing, Err if what's there leads nowhere: that's for its owner
/// to clear up.
pub fn plugin(mac: &Mac, docker: &Docker, name: &str) -> Result<Option<PathBuf>, PathBuf> {
    let extra = docker.config().ok().and_then(|c| Some(c["cliPluginsExtraDirs"].as_array()?.iter().filter_map(|d| Some(PathBuf::from(d.as_str()?))).collect::<Vec<_>>()));
    let mine = docker.dir.join("cli-plugins").join(name);
    let all = extra.unwrap_or_default().into_iter().map(|d| d.join(name)).chain([mine.clone()]).chain(PLUGIN_FOLDERS.map(|d| mac.at(d).join(name)));
    match all.into_iter().find(|f| runs(f)) {
        None if mine.symlink_metadata().is_ok() => Err(mine),
        found => Ok(found),
    }
}

/// One that's installed where docker doesn't look.
pub fn installed_plugin(mac: &Mac, name: &str) -> Option<PathBuf> {
    Some(mac.at(HOMEBREW_PLUGINS).join(name)).filter(|f| runs(f))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::mac::tests::fake;
    use std::os::unix::fs::symlink;

    #[test]
    fn an_installed_docker_comes_first() {
        let mac = fake("client");
        for f in ["/a/docker", "/b/docker", "/app/Contents/Resources/bin/docker"] {
            mac.program(f, "");
        }
        let path = format!("relative:{}:{}:{}", mac.at("/none").display(), mac.at("/b").display(), mac.at("/a").display());
        assert_eq!(which("docker", &path), Some(mac.at("/b/docker")));
        // One that leads nowhere is passed over, as a shell does.
        std::fs::create_dir(mac.at("/dead")).unwrap();
        symlink("/Volumes/gone/docker", mac.at("/dead/docker")).unwrap();
        assert_eq!(which("docker", &format!("{}:{}", mac.at("/dead").display(), mac.at("/a").display())), Some(mac.at("/a/docker")));
        assert_eq!(which("docker", ""), None);
        assert_eq!(own(&mac.at("/app/Contents/MacOS/firdock-cli"), "docker"), Some(mac.at("/app/Contents/Resources/bin/docker")));
        assert_eq!(own(&mac.at("/app/Contents/MacOS/firdock-cli"), "docker-compose"), None);
    }

    #[test]
    fn plugins_are_found_where_docker_looks() {
        let mac = fake("plugins");
        let docker = Docker::new(&mac);
        let at = |n: &str| plugin(&mac, &docker, n);
        assert_eq!(at("docker-compose"), Ok(None));
        mac.program("/usr/local/lib/docker/cli-plugins/docker-compose", "");
        assert_eq!(at("docker-compose"), Ok(Some(mac.at("/usr/local/lib/docker/cli-plugins/docker-compose"))));
        let mine = docker.dir.join("cli-plugins");
        std::fs::create_dir_all(&mine).unwrap();
        symlink("/Applications/Gone.app/docker-buildx", mine.join("docker-buildx")).unwrap();
        assert_eq!(at("docker-buildx"), Err(mine.join("docker-buildx")));
        mac.program("/extra/docker-buildx", "");
        std::fs::write(docker.config_file(), format!(r#"{{"cliPluginsExtraDirs":["{}"]}}"#, mac.at("/extra").display())).unwrap();
        assert_eq!(at("docker-buildx"), Ok(Some(mac.at("/extra/docker-buildx"))));
    }
}
