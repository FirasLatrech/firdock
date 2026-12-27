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
    use objc::runtime::{Object, BOOL, NO, YES};
    use objc::{class, msg_send, sel, sel_impl};

    type Id = *mut Object;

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

    #[link(name = "ServiceManagement", kind = "framework")]
    extern "C" {}

    pub fn login_item(change: Option<bool>) -> Result<&'static str, String> {
        // SMAppServiceStatus
        const ENABLED: isize = 1;
        const REQUIRES_APPROVAL: isize = 2;
        unsafe {
            let service: Id = msg_send![class!(SMAppService), mainAppService];
            let mut error: Id = std::ptr::null_mut();
            let done: BOOL = match change {
                Some(true) => msg_send![service, registerAndReturnError: &mut error],
                Some(false) => msg_send![service, unregisterAndReturnError: &mut error],
                None => YES,
            };
            let status: isize = msg_send![service, status];
            let state = match status {
                ENABLED => "on",
                REQUIRES_APPROVAL => "blocked",
                _ => "off",
            };
            // It also complains when there's nothing to change.
            if done == NO && change != Some(state == "on") && state != "blocked" {
                let says: Id = msg_send![error, localizedDescription];
                let text: *const std::os::raw::c_char = msg_send![says, UTF8String];
                return Err(if text.is_null() { "macOS doesn't say why".into() } else { std::ffi::CStr::from_ptr(text).to_string_lossy().into_owned() });
            }
            Ok(state)
        }
    }

    /// Whether macOS opened the app because the user logged in. It only says so while the app finishes launching.
    pub fn opened_at_login() -> bool {
        const OPEN: u32 = u32::from_be_bytes(*b"oapp");
        const WHY: u32 = u32::from_be_bytes(*b"prdt");
        const LOGIN: u32 = u32::from_be_bytes(*b"lgit");
        unsafe {
            let events: Id = msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
            let event: Id = msg_send![events, currentAppleEvent];
            // Objective-C answers 0 for what isn't there.
            let what: u32 = msg_send![event, eventID];
            let why: Id = msg_send![event, paramDescriptorForKeyword: WHY];
            let why: u32 = msg_send![why, enumCodeValue];
            what == OPEN && why == LOGIN
        }
    }

    /// The user has asked macOS for less motion.
    pub fn calm() -> bool {
        unsafe {
            let workspace: Id = msg_send![class!(NSWorkspace), sharedWorkspace];
            let calm: BOOL = msg_send![workspace, accessibilityDisplayShouldReduceMotion];
            calm != NO
        }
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

    /// A test never changes what starts on this Mac: `firdock setup` asks its throwaway Mac instead.
    pub fn login_item(_: Option<bool>) -> Result<&'static str, String> {
        Err("a test build has no login item".into())
    }

    pub fn opened_at_login() -> bool {
        false
    }

    pub fn calm() -> bool {
        true
    }

    pub fn choose_new(name: &str, _: &App) -> impl Future<Output = Option<PathBuf>> + 'static {
        // A folder stands for "this name, in here", as if only the place was picked.
        let answer = ANSWERS.lock().unwrap().pop_front().and_then(|a| a.into_iter().next()).map(|p| if p.is_dir() { p.join(name) } else { p });
        async move { answer }
    }
}

pub use real::*;

/// Whether the app starts when the user logs in, after `on` or `off` has changed that. "blocked" is when it was
/// turned off in System Settings, where only the user can turn it on again. For `firdock setup login`.
pub fn login_command(what: Option<&str>) -> i32 {
    let change = match what {
        Some("on") => Some(true),
        Some("off") => Some(false),
        _ => None,
    };
    match login_item(change) {
        Ok(state) => {
            println!("{state}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}
