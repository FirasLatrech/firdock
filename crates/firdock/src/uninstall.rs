// `firdock uninstall`: takes Firdock off this Mac. First everything that `firdock setup` has changed goes back, then
// its data, and the app goes to the Trash.
use crate::{channel, is_alive, k8s, reset, setup, stop, Paths};
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const USAGE: &str = "Usage: firdock uninstall [--keep-data] [--yes]

Stops Firdock, takes back what `firdock setup` has changed on this Mac, deletes all containers, images, volumes and
machines, and moves the app to the Trash. With --keep-data they're there again when you install Firdock the next time.
";
const WORD: &str = "uninstall";

/// The app this command belongs to, if it's installed as one.
fn app(exe: &Path) -> Option<PathBuf> {
    let app = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"))?;
    // One that's built from here isn't installed.
    (app.file_name()? == "Firdock.app").then(|| app.to_path_buf())
}

/// Ends the app if it's open, or it would start the VM again.
fn quit(app: &Path) {
    let program = app.join("Contents/MacOS/Firdock").display().to_string();
    let open = Command::new("/usr/bin/pgrep").args(["-xf", &program]).output();
    for pid in open.iter().flat_map(|o| String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.parse::<i32>().ok()).collect::<Vec<_>>()) {
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}

/// A free name in the Trash, as the Finder makes one.
fn in_trash(trash: &Path, name: &str) -> PathBuf {
    let numbered = (2..).map(|n| trash.join(format!("{name} {n}.app")));
    std::iter::once(trash.join(format!("{name}.app"))).chain(numbered).find(|p| p.symlink_metadata().is_err()).unwrap_or_default()
}

fn question(p: &Paths, keep: bool) -> Result<(), String> {
    if !std::io::stdin().is_terminal() {
        return Err("this takes Firdock off your Mac. Say so with: --yes".into());
    }
    let what = reset::contents(p);
    let data = match keep {
        true => "Your containers, images, volumes and machines stay.".to_string(),
        false if what.is_empty() => "There's nothing in it.".into(),
        false => format!("This deletes for good: {what}. To keep them: --keep-data"),
    };
    print!("This takes {} off your Mac. {data}\nType \"{WORD}\" to go on: ", channel::name());
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    if line.trim().trim_matches('"') == WORD { Ok(()) } else { Err("nothing was changed".into()) }
}

pub fn command(p: &Paths, args: &[String]) -> Result<(), String> {
    let has = |a: &str| args.iter().any(|x| x == a);
    if args.iter().any(|a| !matches!(a.as_str(), "--keep-data" | "--yes")) {
        print!("{USAGE}");
        return Ok(());
    }
    let keep = has("--keep-data");
    if !has("--yes") {
        question(p, keep)?;
    }
    let exe = std::env::current_exe().and_then(fs::canonicalize).map_err(|e| e.to_string())?;
    // If the user says no to a password, everything else is still there to try again with.
    setup::undo_all(p).map_err(|e| format!("what the setup has changed couldn't all be put back, so the rest was left alone. {e}"))?;
    k8s::forget(p);
    app(&exe).iter().for_each(|a| quit(a));
    if is_alive(p) {
        stop(p)?;
    }
    if !keep {
        reset::empty(p)?;
        delete_folder(Path::new(&p.home))?;
    }
    let kept = if keep { format!(" Your containers are still in {}.", p.home) } else { String::new() };
    let Some(app) = app(&exe) else {
        println!("Done.{kept}");
        return Ok(());
    };
    let trash = in_trash(&Path::new(&channel::user_home()).join(".Trash"), channel::name());
    match fs::rename(&app, &trash) {
        Ok(()) => println!("Done. The app is in the Trash.{kept}"),
        Err(_) => println!("Done. Drag {} to the Trash.{kept}", app.display()),
    }
    Ok(())
}

/// Only what Firdock puts there. If someone has chosen a folder with other things in it, those stay.
fn delete_folder(home: &Path) -> Result<(), String> {
    const FOLDERS: [&str; 10] = ["image", "config", "log", "run", "updates", "bin", "ssh", "k8s", "cache", "import-partial"];
    const FILES: [&str; 9] = ["config.json", "setup.json", "welcomed", "mac", "lock", "import.lock", "window.json", "default-machine", "data.img"];
    let failed = |path: &Path, e: std::io::Error| format!("{}: {}", path.display(), crate::home::reason(&e));
    for (names, folder) in [(&FOLDERS[..], true), (&FILES[..], false)] {
        for path in names.iter().map(|n| home.join(n)) {
            let gone = if folder && !path.is_symlink() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
            match gone {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(failed(&path, e)),
                _ => {}
            }
        }
    }
    let _ = fs::remove_dir(home);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_things_go() {
        let home = std::env::temp_dir().join(format!("firdock-uninstall-{}", std::process::id()));
        fs::create_dir_all(home.join("run")).unwrap();
        fs::create_dir_all(home.join("mine")).unwrap();
        fs::write(home.join("config.json"), "{}").unwrap();
        fs::write(home.join("run/x"), "").unwrap();
        delete_folder(&home).unwrap();
        assert!(home.join("mine").exists() && !home.join("run").exists() && !home.join("config.json").exists());
        fs::remove_dir(home.join("mine")).unwrap();
        delete_folder(&home).unwrap();
        assert!(!home.exists());
        delete_folder(&home).unwrap();
    }

    #[test]
    fn a_development_build_is_no_installed_app() {
        assert_eq!(app(Path::new("/Applications/Firdock.app/Contents/MacOS/firdock-cli")), Some("/Applications/Firdock.app".into()));
        assert_eq!(app(Path::new("/x/Firdock Dev.app/Contents/MacOS/firdock-cli")), None);
        assert_eq!(app(Path::new("/x/target/release/firdock")), None);
        let trash = std::env::temp_dir().join(format!("firdock-trash-{}", std::process::id()));
        fs::create_dir_all(trash.join("Firdock.app")).unwrap();
        assert_eq!(in_trash(&trash, "Firdock"), trash.join("Firdock 2.app"));
        fs::remove_dir_all(trash).unwrap();
    }
}
