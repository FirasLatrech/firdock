//! Asks the window what VoiceOver would, through the methods macOS calls for it, from within the app. So a script
//! can check that without VoiceOver, and without the permission another app would need.
use gpui::{accessibility_wanted, ACCESS_NEWS};
use objc::runtime::{Class, Object, Sel, BOOL, NO, YES};
use objc::{class, msg_send, sel, sel_impl};
use serde_json::{json, Value};

type Id = *mut Object;

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

unsafe impl objc::Encode for Rect {
    fn encode() -> objc::Encoding {
        unsafe { objc::Encoding::from_str("{CGRect={CGPoint=dd}{CGSize=dd}}") }
    }
}

#[repr(C)]
struct Spot(f64, f64);

unsafe impl objc::Encode for Spot {
    fn encode() -> objc::Encoding {
        unsafe { objc::Encoding::from_str("{CGPoint=dd}") }
    }
}

fn string(o: Id) -> String {
    if o.is_null() {
        return String::new();
    }
    unsafe {
        let o: Id = msg_send![o, description];
        let bytes: *const std::ffi::c_char = msg_send![o, UTF8String];
        std::ffi::CStr::from_ptr(bytes).to_string_lossy().into_owned()
    }
}

fn list(array: Id) -> Vec<Id> {
    if array.is_null() {
        return Vec::new();
    }
    unsafe {
        let n: usize = msg_send![array, count];
        (0..n).map(|i| msg_send![array, objectAtIndex: i]).collect()
    }
}

// macOS may have put a class of its own in between.
fn is_a(o: Id, class: &str) -> bool {
    let is: BOOL = unsafe { msg_send![o, isKindOfClass: Class::get(class).expect("a class of GPUI")] };
    is == YES
}

fn window() -> Option<Id> {
    unsafe {
        let app: Id = msg_send![class!(NSApplication), sharedApplication];
        let windows: Id = msg_send![app, windows];
        list(windows).into_iter().find(|w| is_a(*w, "GPUIWindow"))
    }
}

/// Only what an element offers is asked, as macOS does.
fn offers(o: Id, what: Sel) -> bool {
    let yes: BOOL = unsafe { msg_send![o, isAccessibilitySelectorAllowed: what] };
    yes == YES
}

/// One element: its role, name, value, state, and where it is in the window.
fn told(window: Id, o: Id) -> Vec<Value> {
    unsafe {
        let (role, subrole): (Id, Id) = (msg_send![o, accessibilityRole], msg_send![o, accessibilitySubrole]);
        let label: Id = msg_send![o, accessibilityLabel];
        let value: Id = msg_send![o, accessibilityValue];
        let mut state = Vec::new();
        let flag = |what: Sel, word: &'static str, state: &mut Vec<String>| {
            let on: BOOL = if offers(o, what) { objc::__send_message(o, what, ()).unwrap_or(NO) } else { NO };
            if on == YES {
                state.push(word.to_string());
            }
        };
        flag(sel!(isAccessibilitySelected), "selected", &mut state);
        flag(sel!(isAccessibilityExpanded), "expanded", &mut state);
        flag(sel!(isAccessibilityFocused), "focused", &mut state);
        let enabled: BOOL = msg_send![o, isAccessibilityEnabled];
        if enabled != YES {
            state.push("disabled".into());
        }
        if offers(o, sel!(accessibilityPerformPress)) {
            state.push("press".into());
        }
        for (what, name) in [(sel!(accessibilityHelp), "help"), (sel!(accessibilityPlaceholderValue), "placeholder"), (sel!(accessibilityValueDescription), "says")] {
            let words: Id = if offers(o, what) { objc::__send_message(o, what, ()).unwrap_or(std::ptr::null_mut()) } else { std::ptr::null_mut() };
            if !words.is_null() {
                state.push(format!("{name}={}", string(words)));
            }
        }
        let place: Rect = msg_send![o, accessibilityFrame];
        let around: Rect = msg_send![window, frame];
        let kind = string(role).trim_start_matches("AX").to_string() + &if subrole.is_null() { String::new() } else { format!("/{}", string(subrole).trim_start_matches("AX")) };
        vec![json!(kind), json!(string(label)), json!(string(value)), json!(state.join(" ")), json!((place.x - around.x).round()), json!((around.h - (place.y - around.y) - place.h).round()), json!(place.w.round()), json!(place.h.round())]
    }
}

fn walk(window: Id, o: Id, depth: usize, out: &mut Vec<(usize, Id)>) {
    // The buttons of the title bar are macOS's own.
    if !is_a(o, "GPUIAccessElement") {
        return;
    }
    let parent: Id = unsafe { msg_send![o, accessibilityParent] };
    assert!(depth > 0 || parent == window, "something in the window that doesn't know it's there");
    out.push((depth, o));
    for child in list(unsafe { msg_send![o, accessibilityChildren] }) {
        let parent: Id = unsafe { msg_send![child, accessibilityParent] };
        assert!(parent == o, "a child that doesn't know its parent");
        walk(window, child, depth + 1, out);
    }
}

pub fn ask(line: &str) -> String {
    unsafe {
        let pool: Id = msg_send![class!(NSAutoreleasePool), new];
        let answer = answer(line).unwrap_or_else(|e| format!("error: {e}"));
        let _: () = msg_send![pool, drain];
        answer
    }
}

fn answer(line: &str) -> Result<String, String> {
    let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
    let window = window().ok_or("no window")?;
    match verb {
        "wanted" => return Ok(accessibility_wanted().to_string()),
        "news" => return Ok(json!(std::mem::take(&mut *ACCESS_NEWS.lock())).to_string()),
        "focused" => return Ok(json!(told(window, unsafe { msg_send![window, accessibilityFocusedUIElement] })).to_string()),
        "at" => {
            let n: Vec<f64> = rest.split_whitespace().filter_map(|n| n.parse().ok()).collect();
            let [x, y] = n[..] else { return Err("voice at X Y".into()) };
            let around: Rect = unsafe { msg_send![window, frame] };
            let place = Spot(around.x + x, around.y + around.h - y);
            return Ok(json!(told(window, unsafe { msg_send![window, accessibilityHitTest: place] })).to_string());
        }
        _ => {}
    }
    let mut all = Vec::new();
    for o in list(unsafe { msg_send![window, accessibilityChildren] }) {
        walk(window, o, 0, &mut all);
    }
    if verb.is_empty() {
        return Ok(json!(all.iter().map(|(depth, o)| [vec![json!(depth)], told(window, *o)].concat()).collect::<Vec<_>>()).to_string());
    }
    // `"NAME" 2 more`: the second one of this name.
    let (name, more) = rest.strip_prefix('"').and_then(|r| r.split_once('"')).unwrap_or((rest, ""));
    let more = more.trim();
    let (n, words) = more.split_once(' ').unwrap_or((more, ""));
    let (n, words) = n.parse::<usize>().map_or((1, more), |n| (n, words));
    let named = |o: Id| unsafe { string(msg_send![o, accessibilityLabel]) };
    let exact: Vec<Id> = all.iter().map(|a| a.1).filter(|o| named(*o) == name).collect();
    let near: Vec<Id> = all.iter().map(|a| a.1).filter(|o| named(*o).contains(name)).collect();
    let o = *(if exact.is_empty() { near } else { exact }).get(n.max(1) - 1).ok_or(format!("nothing is called {name}"))?;
    let act = |what: Sel| -> Result<String, String> {
        if !offers(o, what) {
            return Err(format!("{name} can't do that"));
        }
        let done: BOOL = unsafe { objc::__send_message(o, what, ()) }.map_err(|e| e.to_string())?;
        if done == YES { Ok("ok".into()) } else { Err(format!("{name} didn't do that")) }
    };
    match verb {
        "press" => act(sel!(accessibilityPerformPress)),
        "more" => act(sel!(accessibilityPerformIncrement)),
        "less" => act(sel!(accessibilityPerformDecrement)),
        "menu" => act(sel!(accessibilityPerformShowMenu)),
        "focus" if offers(o, sel!(setAccessibilityFocused:)) => {
            let _: () = unsafe { msg_send![o, setAccessibilityFocused: YES] };
            Ok("ok".into())
        }
        "write" if offers(o, sel!(setAccessibilityValue:)) => {
            let text = std::ffi::CString::new(words).map_err(|e| e.to_string())?;
            unsafe {
                let text: Id = msg_send![class!(NSString), stringWithUTF8String: text.as_ptr()];
                let _: () = msg_send![o, setAccessibilityValue: text];
            }
            Ok("ok".into())
        }
        // What VoiceOver offers for a row, and whether each of them can be done.
        "actions" => {
            let custom = if offers(o, sel!(accessibilityCustomActions)) { list(unsafe { msg_send![o, accessibilityCustomActions] }) } else { Vec::new() };
            let custom: Vec<String> = custom.into_iter().map(|a| string(unsafe { msg_send![a, name] })).collect();
            let plain: Vec<String> = list(unsafe { msg_send![o, accessibilityActionNames] }).into_iter().map(string).collect();
            Ok(json!([plain, custom]).to_string())
        }
        "show" => {
            unsafe {
                let action: Id = msg_send![class!(NSString), stringWithUTF8String: c"AXScrollToVisible".as_ptr()];
                let _: () = msg_send![o, accessibilityPerformAction: action];
            }
            Ok("ok".into())
        }
        // The text of a field line by line, as it's read out.
        "lines" => unsafe {
            let n: isize = msg_send![o, accessibilityNumberOfCharacters];
            let last: isize = msg_send![o, accessibilityLineForIndex: n];
            let lines: Vec<String> = (0..=last)
                .map(|i| {
                    let range: Range = msg_send![o, accessibilityRangeForLine: i];
                    string(msg_send![o, accessibilityStringForRange: range])
                })
                .collect();
            Ok(json!(lines).to_string())
        },
        "focus" | "write" => Err(format!("{name} can't do that")),
        _ => Err(format!("unknown action voice {verb}")),
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Range(usize, usize);

unsafe impl objc::Encode for Range {
    fn encode() -> objc::Encoding {
        unsafe { objc::Encoding::from_str("{_NSRange=QQ}") }
    }
}
