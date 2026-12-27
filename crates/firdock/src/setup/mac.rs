// The Mac as the setup sees it: the one place that knows where its files are, and runs what changes it.
//
// With FIRDOCK_ROOT set to a folder all of this is in there instead, for tests: the user's home, /etc, and the
// programs that ask for a password, change what the Mac trusts or what starts on login. A program or file that
// isn't in there fails, so a test can't reach the real one by forgetting something.
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{IsTerminal, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, OnceLock};
use std::time::Duration;

/// Some people's startup files take seconds.
const SHELL_PATIENCE: Duration = Duration::from_secs(10);
const MARK: &str = "FIRDOCK";

type Environment = HashMap<String, String>;

pub struct Mac {
    root: String,
    pub home: String,
    /// The shell that new terminal windows open.
    pub shell: String,
    /// Someone sits at a terminal, so questions and passwords go there.
    pub terminal: bool,
    environment: OnceLock<Result<Environment, String>>,
}

impl Mac {
    pub fn new() -> Result<Mac, String> {
        let root = match std::env::var("FIRDOCK_ROOT") {
            // Also when it's empty: a test with a mistake in it mustn't end up on the real Mac.
            Ok(r) => fs::canonicalize(&r).ok().filter(|r| r.parent().is_some()).ok_or(format!("FIRDOCK_ROOT is no folder: '{r}'"))?.display().to_string(),
            Err(_) => String::new(),
        };
        let real = root.is_empty();
        let shell = std::env::var("SHELL").ok().filter(|_| !real).or_else(login_shell).unwrap_or("/bin/zsh".into());
        let home = if real { crate::channel::user_home() } else { format!("{root}/home") };
        Ok(Mac { root, home, shell, terminal: std::io::stdin().is_terminal(), environment: OnceLock::new() })
    }

    /// Where something outside the user's home is: "/etc/resolver".
    pub fn at(&self, path: &str) -> PathBuf {
        PathBuf::from(format!("{}{path}", self.root))
    }

    /// A path as people write it, with ~ for their home.
    pub fn short(&self, path: &Path) -> String {
        path.strip_prefix(&self.home).map_or(path.display().to_string(), |rest| format!("~/{}", rest.display()))
    }

    pub fn is_real(&self) -> bool {
        self.root.is_empty()
    }

    fn within(&self, path: &Path) -> Result<(), String> {
        path.starts_with(&self.root).then_some(()).ok_or(format!("{} isn't in FIRDOCK_ROOT", path.display()))
    }

    /// Runs one of macOS's programs. What it complains about is the error.
    pub fn run(&self, program: &Path, args: &[&str]) -> Result<String, String> {
        self.within(program)?;
        let name = program.file_name().unwrap_or_default().to_string_lossy();
        let out = Command::new(program).args(args).stdin(Stdio::null()).output().map_err(|e| format!("{name}: {e}"))?;
        let said = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
        match out.status.success() {
            true => Ok(said(&out.stdout)),
            false => Err(Some(said(&out.stderr)).filter(|e| !e.is_empty()).unwrap_or(format!("{name} failed"))),
        }
    }

    /// Runs a script as the administrator. In a terminal the password is asked for there. Otherwise macOS shows
    /// its own dialog, with `why` in it.
    pub fn as_admin(&self, script: &str, why: &str) -> Result<(), String> {
        if self.terminal {
            let sudo = self.at("/usr/bin/sudo");
            self.within(&sudo)?;
            let done = Command::new(sudo).args(["-p", &format!("{why}\nPassword: "), "/bin/sh", "-c", script]).status().map_err(|e| format!("sudo: {e}"))?;
            return done.success().then_some(()).ok_or("Nothing was changed: that needs an administrator's password.".into());
        }
        let text = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let ask = format!("do shell script {} with prompt {} with administrator privileges", text(script), text(why));
        // AppleScript words its errors in the Mac's language, but the numbers are the same everywhere.
        self.run(&self.at("/usr/bin/osascript"), &["-e", &ask]).map(|_| ()).map_err(|e| match e {
            e if e.contains("(-128)") => "Nothing was changed, because the password dialog was cancelled.".into(),
            e if e.contains("(-1713)") => "Nothing was changed, because nobody can answer a dialog here. Do it in a terminal, where it asks for the password itself.".into(),
            e => e,
        })
    }

    /// Replaces what's in a file in one step: through a link if it is one, and with the mode it had.
    pub fn write(&self, path: &Path, text: &str, mode: u32) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("{} can't be written: {}", path.display(), reason(&e));
        let file = match fs::canonicalize(path) {
            Ok(real) => {
                // Moving a new file over a write-protected one works, but isn't what its owner wanted.
                OpenOptions::new().append(true).open(&real).map_err(failed)?;
                real
            }
            Err(_) if path.is_symlink() => return Err(format!("{} is a link to a file that isn't there", path.display())),
            Err(_) => path.to_path_buf(),
        };
        self.within(&file)?;
        let mode = fs::metadata(&file).map_or(mode, |m| m.permissions().mode() & 0o7777);
        let new = PathBuf::from(format!("{}.firdock-new", file.display()));
        let written = OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(&new).and_then(|mut f| {
            f.write_all(text.as_bytes())?;
            f.set_permissions(fs::Permissions::from_mode(mode))?;
            f.sync_all()?;
            fs::rename(&new, &file)
        });
        written.map_err(|e| {
            let _ = fs::remove_file(&new);
            failed(e)
        })
    }

    pub fn remove(&self, path: &Path) -> Result<(), String> {
        self.within(path)?;
        fs::remove_file(path).map_err(|e| format!("{} can't be deleted: {}", path.display(), reason(&e)))
    }

    pub fn make_folder(&self, path: &Path) -> Result<(), String> {
        self.within(path)?;
        fs::create_dir(path).map_err(|e| format!("{} can't be made: {}", path.display(), reason(&e)))
    }

    /// Whether it's gone, which it only is if nothing was in it.
    pub fn remove_folder(&self, path: &Path) -> bool {
        self.within(path).is_ok() && fs::remove_dir(path).is_ok()
    }

    pub fn link(&self, to: &Path, at: &Path) -> Result<(), String> {
        self.within(at)?;
        std::os::unix::fs::symlink(to, at).map_err(|e| format!("{} can't be linked: {}", at.display(), reason(&e)))
    }

    /// What a new terminal window finds in its environment. That takes running the user's startup files, as a
    /// terminal does, so it's done once and only when it matters.
    pub fn environment(&self) -> Result<&Environment, String> {
        self.environment.get_or_init(|| self.ask_shell()).as_ref().map_err(String::clone)
    }

    /// After a change to the startup files.
    pub fn forget_environment(&mut self) {
        self.environment = OnceLock::new();
    }

    fn ask_shell(&self) -> Result<Environment, String> {
        // Startup files may print anything, so what counts is between two marks.
        let script = format!("printf '\\n%s\\0' {MARK}; /usr/bin/env -0; printf '%s\\0' {MARK}");
        let mut c = Command::new(&self.shell);
        c.args(["-i", "-l", "-c", &script]).env_clear().envs(self.fresh_environment()).current_dir("/");
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        // Away from this terminal, and in one group with whatever the startup files leave running.
        unsafe { c.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }) };
        let mut child = c.spawn().map_err(|e| format!("{} doesn't start: {}", self.shell, reason(&e)))?;
        let mut out = child.stdout.take().ok_or("no output")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut text, mut buf) = (Vec::new(), [0; 8192]);
            // Something in the background may hold on to the output, so this doesn't wait for its end.
            while parse_environment(&text).is_none() {
                match out.read(&mut buf) {
                    Ok(n @ 1..) => text.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            let _ = tx.send(parse_environment(&text));
        });
        let found = rx.recv_timeout(SHELL_PATIENCE);
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.wait();
        let shell = &self.shell;
        found.map_err(|_| format!("{shell} takes longer than {} s to start", SHELL_PATIENCE.as_secs()))?.ok_or(format!("{shell} didn't say what's in its environment"))
    }

    /// What macOS gives a terminal before any startup file has run.
    fn fresh_environment(&self) -> Vec<(&'static str, String)> {
        let user = std::env::var("USER").unwrap_or_default();
        let tmp = std::env::temp_dir().display().to_string();
        let path = "/usr/bin:/bin:/usr/sbin:/sbin".to_string();
        vec![("HOME", self.home.clone()), ("SHELL", self.shell.clone()), ("LOGNAME", user.clone()), ("USER", user), ("TMPDIR", tmp), ("PATH", path), ("TERM", "dumb".into())]
    }

    /// What the user's shell answers to a line that needs none of the startup files for terminals.
    pub fn quick_answer(&self, line: &str) -> Option<String> {
        let out = Command::new(&self.shell).args(["-c", line]).env_clear().envs(self.fresh_environment()).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        String::from_utf8(out.stdout).ok().filter(|t| !t.is_empty())
    }
}

/// None if it was cut off.
fn parse_environment(text: &[u8]) -> Option<Environment> {
    let mut items = text.split(|b| *b == 0);
    items.find(|i| i.strip_suffix(MARK.as_bytes()).is_some_and(|before| before.ends_with(b"\n")))?;
    let mut out = Environment::new();
    for i in items {
        if i == MARK.as_bytes() {
            return Some(out);
        }
        if let Some((k, v)) = String::from_utf8_lossy(i).split_once('=') {
            out.insert(k.into(), v.into());
        }
    }
    None
}

fn login_shell() -> Option<String> {
    let mut buf = [0; 4096];
    unsafe {
        let mut user: libc::passwd = std::mem::zeroed();
        let mut found = std::ptr::null_mut();
        libc::getpwuid_r(libc::getuid(), &mut user, buf.as_mut_ptr(), buf.len(), &mut found);
        (!found.is_null()).then(|| std::ffi::CStr::from_ptr(user.pw_shell).to_string_lossy().into_owned())
    }
}

/// An error without Rust's "(os error 13)".
pub fn reason(e: &std::io::Error) -> String {
    let text = e.to_string();
    text.split(" (os error").next().unwrap_or(&text).to_string()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A throwaway Mac in a folder of its own, which goes away with it.
    pub struct Fake(pub Mac, PathBuf);

    impl std::ops::Deref for Fake {
        type Target = Mac;
        fn deref(&self) -> &Mac {
            &self.0
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.1);
        }
    }

    pub fn fake(name: &str) -> Fake {
        let root = std::env::temp_dir().join(format!("firdock-mac-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home")).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let text = root.display().to_string();
        Fake(Mac { home: format!("{text}/home"), root: text, shell: "/bin/zsh".into(), terminal: false, environment: OnceLock::new() }, root)
    }

    impl Fake {
        /// A program that writes down what it was asked, and then does this.
        pub fn program(&self, path: &str, script: &str) {
            let file = self.at(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, format!("#!/bin/sh\nfor a in \"$0\" \"$@\"; do printf '%s\\n' \"$a\"; done >> '{}/calls'\n{script}\n", self.at("").display())).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }

        pub fn calls(&self) -> String {
            fs::read_to_string(self.at("/calls")).unwrap_or_default()
        }
    }

    #[test]
    fn nothing_outside_a_test_folder_is_touched() {
        let mac = fake("outside");
        assert!(mac.write(Path::new("/tmp/firdock-must-not-exist"), "x", 0o600).unwrap_err().contains("FIRDOCK_ROOT"));
        assert!(mac.run(Path::new("/usr/bin/true"), &[]).unwrap_err().contains("FIRDOCK_ROOT"));
        assert!(mac.remove(Path::new("/tmp/firdock-must-not-exist")).unwrap_err().contains("FIRDOCK_ROOT"));
        // Nor through a link that leads out.
        std::os::unix::fs::symlink("/etc/hosts", mac.at("/home/hosts")).unwrap();
        assert!(mac.write(&mac.at("/home/hosts"), "x", 0o600).is_err());
        // A program that the test didn't provide isn't the Mac's own.
        assert!(mac.as_admin("true", "why").is_err());
    }

    #[test]
    fn files_keep_their_links_and_modes() {
        let mac = fake("write");
        let (file, link) = (mac.at("/home/dots"), mac.at("/home/.zprofile"));
        fs::write(&file, "old").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink("dots", &link).unwrap();
        mac.write(&link, "new", 0o644).unwrap();
        assert!(link.is_symlink() && fs::read_to_string(&file).unwrap() == "new");
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o440)).unwrap();
        assert!(mac.write(&link, "more", 0o644).unwrap_err().contains("ermission denied"));
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        std::os::unix::fs::symlink("nowhere", mac.at("/home/dead")).unwrap();
        assert!(mac.write(&mac.at("/home/dead"), "x", 0o644).unwrap_err().contains("isn't there"));
        assert_eq!(fs::read_dir(mac.at("/home")).unwrap().count(), 3, "nothing is left lying around");
    }

    #[test]
    fn the_password_dialog_gets_exactly_the_script() {
        let mut mac = fake("admin");
        mac.program("/usr/bin/osascript", "");
        mac.as_admin(r#"printf 'a\n' > "/x y""#, "Firdock wants \"this\".").unwrap();
        assert!(mac.calls().ends_with("-e\ndo shell script \"printf 'a\\\\n' > \\\"/x y\\\"\" with prompt \"Firdock wants \\\"this\\\".\" with administrator privileges\n"), "{}", mac.calls());
        mac.program("/usr/bin/osascript", "echo '0:5: execution error: Annulé par l’utilisateur. (-128)' >&2; exit 1");
        assert!(mac.as_admin("true", "why").unwrap_err().contains("cancelled"));
        mac.program("/usr/bin/osascript", "echo 'sh: disk full (1)' >&2; exit 1");
        assert_eq!(mac.as_admin("true", "why").unwrap_err(), "sh: disk full (1)");
        mac.program("/usr/bin/sudo", "");
        mac.0.terminal = true;
        mac.as_admin("echo \"$HOME\"", "Firdock adds a file.").unwrap();
        assert!(mac.calls().ends_with("/usr/bin/sudo\n-p\nFirdock adds a file.\nPassword: \n/bin/sh\n-c\necho \"$HOME\"\n"), "{}", mac.calls());
    }

    #[test]
    fn a_shell_says_what_new_windows_get() {
        let mac = fake("shell");
        fs::write(mac.at("/home/.zprofile"), "echo hello; sleep 30 &\nexport PATH=\"$PATH:/from/zprofile\"\n").unwrap();
        fs::write(mac.at("/home/.zshrc"), "printf FIRDOCK; export EMPTY= LINES2=$'a\\nb'\n").unwrap();
        let e = mac.environment().unwrap();
        assert!(e["PATH"].ends_with(":/from/zprofile"), "{}", e["PATH"]);
        assert_eq!((e["EMPTY"].as_str(), e["LINES2"].as_str(), e["HOME"].as_str()), ("", "a\nb", mac.home.as_str()));
        assert_eq!(mac.quick_answer("printf %s \"${ZDOTDIR:-$HOME}\"").unwrap(), mac.home);
    }

    #[test]
    fn half_an_environment_is_none() {
        assert!(parse_environment(b"noise\nFIRDOCK\0A=1\0B=2").is_none());
        assert!(parse_environment(b"").is_none());
        let e = parse_environment(b"FIRDOCK\0\nFIRDOCK\0A=1=2\0B=\xff\0FIRDOCK\0more").unwrap();
        assert_eq!((e["A"].as_str(), e.len()), ("1=2", 2));
    }
}
