//! Lets a script use the app without a screen: only in builds with the `drive` feature, never in the
//! app itself. The window isn't shown. Each line sent to the socket in `FIRDOCK_UI_DRIVE` is one
//! action, answered with one line:
//!
//!   click X Y | click "text" [n]   double X Y   right X Y   move X Y   drag X Y X2 Y2   scroll X Y DY
//!   cmd-click X Y   shift-click X Y   drop X Y /path|/other   key cmd-k   type some text
//!   pick /path|/other   opened   clipboard   size W H   shot /path.png   text   quit   dock-quit   log-out
//!   menu   menu open|close|VERB:TARGET   asked   frames
//!   voice   voice press|focus|menu|more|less|show|actions|lines "NAME" [n]   voice write "NAME" text
//!   voice at X Y   voice focused   voice news   voice wanted
//!
//! `text` lists what's written on the screen, each with its box, as JSON. An icon is there as `[Delete]`, by the
//! words that show when the pointer rests on it. No file panel, browser or Finder
//! window opens and the Mac's clipboard isn't touched: `pick` answers the next file panel (without a path:
//! cancels it), `opened` lists what would have been opened since the last time, and `clipboard` is what was copied.
//! `menu` lists the menu of the icon in the menu bar, which isn't there either, and does what its rows do.
//! `asked` lists what Docker was asked since the last time. Each of these keeps the VM awake a while longer.
//! `frames` is how many times the window has drawn itself, not counting what a script made it draw.
//! `voice` lists what VoiceOver is told: how deep, role, name, value, state and place of everything there is, and
//! does what VoiceOver would do with one of them. `voice news` is what it was told by itself since the last time.
//! `quit` ends the app. `dock-quit` and `log-out` ask it to end, as the Dock does, and macOS before a log out.
mod voice;

use futures::channel::{mpsc, oneshot};
use futures::StreamExt;
use gpui::*;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;

type Request = (String, oneshot::Sender<String>);

pub static ASKED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn install(cx: &mut App) {
    let Ok(path) = std::env::var("FIRDOCK_UI_DRIVE") else { return };
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).expect("the socket in FIRDOCK_UI_DRIVE can't be made");
    let (tx, mut rx) = mpsc::unbounded::<Request>();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let Ok(mut out) = stream.try_clone() else { return };
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    let (reply, answer) = oneshot::channel();
                    let _ = tx.unbounded_send((line, reply));
                    let text = futures::executor::block_on(answer).unwrap_or_else(|_| "error: the app is gone".into());
                    let _ = writeln!(out, "{text}");
                }
            });
        }
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Some((line, reply)) = rx.next().await {
            let answer = match line.strip_prefix("voice") {
                // macOS asks between two things the app does, not in the middle of one.
                Some(rest) => voice::ask(rest.trim()),
                None => cx.update(|cx| run(&line, cx)).unwrap_or_else(|e| format!("error: {e}")),
            };
            let _ = reply.send(answer);
        }
    })
    .detach();
}

fn run(line: &str, cx: &mut App) -> String {
    let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
    if verb == "quit" {
        cx.quit();
        return "ok".into();
    }
    if let "dock-quit" | "log-out" = verb {
        wish_to_quit(verb == "log-out");
        return "ok".into();
    }
    if verb == "frames" {
        return FRAMES.load(std::sync::atomic::Ordering::Relaxed).to_string();
    }
    let Some(window) = cx.windows().first().copied() else { return "error: no window".into() };
    window.update(cx, |_, window, cx| act(verb, rest, window, cx)).unwrap_or_else(|e| format!("error: {e}"))
}

fn act(verb: &str, rest: &str, window: &mut Window, cx: &mut App) -> String {
    let n: Vec<f32> = rest.split_whitespace().map_while(|x| x.parse().ok()).collect();
    let at = |i: usize| Some(point(px(*n.get(i)?), px(*n.get(i + 1)?)));
    // What's under the pointer comes from the last frame, which nothing drew: the window is hidden.
    window.refresh();
    window.draw(cx).clear();
    match verb {
        "click" | "double" | "right" | "cmd-click" | "shift-click" => {
            let Some(place) = at(0).or_else(|| find(rest, window)) else { return format!("error: {rest} isn't on the screen") };
            let button = if verb == "right" { MouseButton::Right } else { MouseButton::Left };
            let held = Modifiers { platform: verb == "cmd-click", shift: verb == "shift-click", ..Default::default() };
            press(place, button, held, if verb == "double" { 2 } else { 1 }, window, cx);
        }
        "drop" => {
            let (Some(position), Some(paths)) = (at(0), rest.splitn(3, ' ').nth(2)) else { return "error: drop X Y /path".into() };
            window.simulate_event(PlatformInput::FileDrop(FileDropEvent::Entered { position, paths: ExternalPaths::new(split_paths(paths)) }), cx);
            window.draw(cx).clear();
            window.simulate_event(PlatformInput::FileDrop(FileDropEvent::Submit { position }), cx);
        }
        "pick" => crate::mac::ANSWERS.lock().unwrap().push_back(split_paths(rest)),
        "opened" => return serde_json::json!(std::mem::take(&mut *crate::mac::OPENED.lock().unwrap())).to_string(),
        "asked" => return serde_json::json!(std::mem::take(&mut *ASKED.lock().unwrap())).to_string(),
        "menu" if rest.is_empty() => return serde_json::json!(crate::status::listed()).to_string(),
        "menu" => crate::status::pretend(rest),
        "clipboard" => return serde_json::json!(cx.read_from_clipboard().and_then(|c| c.text())).to_string(),
        "move" => {
            let Some(position) = at(0).or_else(|| find(rest, window)) else { return "error: move X Y".into() };
            window.simulate_event(PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }), cx);
        }
        "drag" => {
            let (Some(from), Some(to)) = (at(0), at(2)) else { return "error: drag X Y X2 Y2".into() };
            window.simulate_event(PlatformInput::MouseMove(MouseMoveEvent { position: from, ..Default::default() }), cx);
            window.simulate_event(PlatformInput::MouseDown(MouseDownEvent { position: from, click_count: 1, ..Default::default() }), cx);
            for i in 1..=8 {
                window.draw(cx).clear();
                let position = from + (to - from) * (i as f32 / 8.);
                window.simulate_event(PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: Some(MouseButton::Left), ..Default::default() }), cx);
            }
            window.simulate_event(PlatformInput::MouseUp(MouseUpEvent { position: to, click_count: 1, ..Default::default() }), cx);
        }
        "scroll" => {
            let (Some(position), Some(dy)) = (at(0), n.get(2)) else { return "error: scroll X Y DY".into() };
            window.simulate_event(PlatformInput::ScrollWheel(ScrollWheelEvent { position, delta: ScrollDelta::Pixels(point(px(0.), px(*dy))), ..Default::default() }), cx);
        }
        "key" => match Keystroke::parse(rest) {
            Ok(k) => {
                window.dispatch_keystroke(k, cx);
            }
            Err(e) => return format!("error: {e}"),
        },
        "type" => {
            for c in rest.chars() {
                let key = if c == ' ' { "space".to_string() } else { c.to_lowercase().to_string() };
                window.dispatch_keystroke(Keystroke { key, key_char: Some(c.to_string()), modifiers: Modifiers { shift: c.is_uppercase(), ..Default::default() } }, cx);
                window.draw(cx).clear();
            }
        }
        "size" => {
            let (Some(w), Some(h)) = (n.first(), n.get(1)) else { return "error: size W H".into() };
            window.resize(size(px(*w), px(*h)));
        }
        "text" => {
            let all: Vec<serde_json::Value> = window.painted_text().iter().map(|(t, b)| serde_json::json!([t, f32::from(b.origin.x).round(), f32::from(b.origin.y).round(), f32::from(b.size.width).round(), f32::from(b.size.height).round()])).collect();
            return serde_json::Value::Array(all).to_string();
        }
        "shot" => {
            let Some((w, h, mut pixels)) = window.snapshot(cx) else { return "error: nothing was drawn".into() };
            // The window is see-through where macOS blurs what's behind it. A plain dark grey stands in.
            const BEHIND: [u32; 3] = [0x33, 0x2f, 0x2f];
            for p in pixels.chunks_exact_mut(4) {
                let left = 255 - p[3] as u32;
                for (c, b) in p.iter_mut().zip(BEHIND) {
                    *c = (*c as u32 + b * left / 255).min(255) as u8;
                }
                p[3] = 255;
                p.swap(0, 2);
            }
            if let Err(e) = image::save_buffer(rest, &pixels, w, h, image::ExtendedColorType::Rgba8) {
                return format!("error: {e}");
            }
        }
        _ => return format!("error: unknown action {verb}"),
    }
    "ok".into()
}

/// Sends the app the event that the Dock sends, or macOS before a log out. As there, it comes from the run loop, also
/// while the app thinks about an earlier one.
fn wish_to_quit(session_ends: bool) {
    use objc::{class, msg_send, runtime::Object, sel, sel_impl};
    use std::ffi::c_void;
    extern "C" {
        static kCFRunLoopCommonModes: *const c_void;
        fn CFRunLoopGetMain() -> *mut c_void;
        fn CFRunLoopPerformBlock(on: *mut c_void, modes: *const c_void, block: *const c_void);
    }
    let code = |name: &[u8; 4]| u32::from_be_bytes(*name);
    let send = block::ConcreteBlock::new(move || unsafe {
        let kind = class!(NSAppleEventDescriptor);
        let here: *mut Object = msg_send![kind, currentProcessDescriptor];
        let event: *mut Object = msg_send![kind, appleEventWithEventClass: code(b"aevt") eventID: code(b"quit") targetDescriptor: here returnID: -1i16 transactionID: 0i32];
        if session_ends {
            let why: *mut Object = msg_send![kind, descriptorWithTypeCode: code(b"rlgo")];
            let _: () = msg_send![event, setAttributeDescriptor: why forKeyword: code(b"why?")];
        }
        let _: *mut Object = msg_send![event, sendEventWithOptions: 1usize timeout: 1f64 error: std::ptr::null_mut::<Object>()];
    })
    .copy();
    unsafe { CFRunLoopPerformBlock(CFRunLoopGetMain(), kCFRunLoopCommonModes, (&raw const *send).cast()) };
}

fn split_paths(list: &str) -> Vec<std::path::PathBuf> {
    list.split('|').filter(|p| !p.is_empty()).map(Into::into).collect()
}

fn press(position: Point<Pixels>, button: MouseButton, modifiers: Modifiers, clicks: usize, window: &mut Window, cx: &mut App) {
    window.simulate_event(PlatformInput::MouseMove(MouseMoveEvent { position, modifiers, ..Default::default() }), cx);
    window.draw(cx).clear();
    for click_count in 1..=clicks {
        window.simulate_event(PlatformInput::MouseDown(MouseDownEvent { button, position, modifiers, click_count, ..Default::default() }), cx);
        window.simulate_event(PlatformInput::MouseUp(MouseUpEvent { button, position, modifiers, click_count }), cx);
    }
}

// The middle of the n-th text on the screen that is exactly this, `"Images" 2`, or else that contains it.
fn find(what: &str, window: &Window) -> Option<Point<Pixels>> {
    let (text, n) = match what.strip_prefix('"').and_then(|w| w.rsplit_once('"')) {
        Some((text, n)) => (text, n.trim().parse().unwrap_or(1)),
        None => (what, 1usize),
    };
    let all = window.painted_text();
    let exact: Vec<_> = all.iter().filter(|(t, _)| t == text).collect();
    let hits = if exact.is_empty() { all.iter().filter(|(t, _)| t.contains(text)).collect() } else { exact };
    hits.get(n.checked_sub(1)?).map(|(_, b)| b.center())
}
