//! What reaches the Mac outside the window: opening links, files and folders, and asking the user for one.
//! A script that uses the app answers for itself (see `drive.rs`), so nothing shows up on the screen of
//! whoever is using the Mac meanwhile.
use gpui::*;
use std::future::Future;
use std::path::{Path, PathBuf};

/// Opens a link, a file or a folder with whatever the Mac uses for it.
pub fn open(what: &str) {
    run(vec![what.to_string()]);
}

/// Shows a file in the Finder.
pub fn reveal(path: &Path) {
    run(vec!["-R".into(), path.display().to_string()]);
}

/// The window every Mac app has, with its icon, name and version.
pub fn about() {
    #[cfg(not(feature = "drive"))]
    unsafe {
        use objc::{class, msg_send, sel, sel_impl};
        let app: *mut objc::runtime::Object = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, orderFrontStandardAboutPanel: app];
    }
    #[cfg(feature = "drive")]
    run(vec!["About".into()]);
}

/// Where saved files go unless the user says otherwise.
pub fn downloads() -> PathBuf {
    let home = if cfg!(feature = "drive") { crate::channel::home() } else { std::env::var("HOME").unwrap_or_default() };
    PathBuf::from(home).join("Downloads")
}

#[cfg(not(feature = "drive"))]
mod real {
    use super::*;

    // `open` takes a moment, which the window shouldn't wait for.
    pub fn run(args: Vec<String>) {
        std::thread::spawn(move || std::process::Command::new("/usr/bin/open").args(args).status());
    }

    /// Asks for files or folders. None when the user changes their mind.
    pub fn choose(options: PathPromptOptions, cx: &App) -> impl Future<Output = Option<Vec<PathBuf>>> + 'static {
        let answer = cx.prompt_for_paths(options);
        async move { answer.await.ok()?.ok()? }
    }

    /// Asks where to put a new file.
    pub fn choose_new(name: &str, cx: &App) -> impl Future<Output = Option<PathBuf>> + 'static {
        let answer = cx.prompt_for_new_path(&downloads(), Some(name));
        async move { answer.await.ok()?.ok()? }
    }
}

#[cfg(feature = "drive")]
mod real {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// What would have been opened, for the script to look at.
    pub static OPENED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// The script's answers to the next questions.
    pub static ANSWERS: Mutex<VecDeque<Vec<PathBuf>>> = Mutex::new(VecDeque::new());

    pub fn run(args: Vec<String>) {
        OPENED.lock().unwrap().push(args.join(" "));
    }

    pub fn choose(_: PathPromptOptions, _: &App) -> impl Future<Output = Option<Vec<PathBuf>>> + 'static {
        let answer = ANSWERS.lock().unwrap().pop_front().filter(|a| !a.is_empty());
        async move { answer }
    }

    pub fn choose_new(name: &str, _: &App) -> impl Future<Output = Option<PathBuf>> + 'static {
        // A folder stands for "this name, in here", as if only the place was picked.
        let answer = ANSWERS.lock().unwrap().pop_front().and_then(|a| a.into_iter().next()).map(|p| if p.is_dir() { p.join(name) } else { p });
        async move { answer }
    }
}

pub use real::*;
