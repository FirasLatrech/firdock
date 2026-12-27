//! Lets a script use the app without a screen: only in builds with the `drive` feature, never in the
//! app itself. The window isn't shown. Each line sent to the socket in `FIRDOCK_UI_DRIVE` is one
//! action, answered with one line:
//!
//!   click X Y | click "text" [n]   double X Y   right X Y   move X Y   drag X Y X2 Y2   scroll X Y DY
//!   key cmd-k   type some text   size W H   shot /path.png   text   quit
//!
//! `text` lists what's written on the screen, each with its box, as JSON.
use futures::channel::{mpsc, oneshot};
use futures::StreamExt;
use gpui::*;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;

type Request = (String, oneshot::Sender<String>);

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
            let answer = cx.update(|cx| run(&line, cx)).unwrap_or_else(|e| format!("error: {e}"));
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
        "click" | "double" | "right" => {
            let Some(place) = at(0).or_else(|| find(rest, window)) else { return format!("error: {rest} isn't on the screen") };
            let button = if verb == "right" { MouseButton::Right } else { MouseButton::Left };
            press(place, button, if verb == "double" { 2 } else { 1 }, window, cx);
        }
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

fn press(position: Point<Pixels>, button: MouseButton, clicks: usize, window: &mut Window, cx: &mut App) {
    window.simulate_event(PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }), cx);
    window.draw(cx).clear();
    for click_count in 1..=clicks {
        window.simulate_event(PlatformInput::MouseDown(MouseDownEvent { button, position, click_count, ..Default::default() }), cx);
        window.simulate_event(PlatformInput::MouseUp(MouseUpEvent { button, position, click_count, ..Default::default() }), cx);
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
