#![allow(unexpected_cfgs)] // objc 0.2 macros
mod builds;
mod cleanup;
mod cluster;
mod commands;
mod compose;
mod data;
mod docker;
#[cfg(feature = "drive")]
mod drive;
mod explain;
mod grpc;
mod input;
mod inspect;
mod keys;
mod lines;
mod logos;
mod login;
mod logs;
mod mac;
mod memory;
mod menu;
mod networks;
mod pane;
mod pull;
mod recreate;
mod run;
mod setup;
mod status;
mod terminal;
mod theme;
mod transfer;
mod ui;
mod update;
mod usage;
mod work;
#[path = "../../common/channel.rs"]
pub mod channel;
#[path = "../../common/json_text.rs"]
mod json_text;

use gpui::*;
use std::borrow::Cow;

struct Assets;

macro_rules! icons {
    ($($name:literal),*) => {
        fn icon_bytes(path: &str) -> Option<&'static [u8]> {
            match path {
                $(concat!("icons/", $name, ".svg") => Some(include_bytes!(concat!("../assets/icons/", $name, ".svg"))),)*
                _ => None,
            }
        }
    };
}

icons!(
    "activity", "alert", "arrow_left", "box", "check", "chevron_down", "chevron_right", "chevron_up", "clean", "close", "copy", "delete", "download",
    "drive", "filter", "folder", "globe", "hammer", "layers", "loading", "logo", "monitor", "more", "network", "note", "pause", "play", "plug", "plus",
    "refresh", "search", "settings", "shell", "stop", "upload", "wheel", "x"
);

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        let logo = path.strip_prefix("logos/").and_then(|p| p.strip_suffix(".svg")).and_then(logos::svg);
        Ok(icon_bytes(path).or(logo).map(Cow::Borrowed))
    }
    fn list(&self, _: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

pub fn open_window(cx: &mut App) {
    if let Some(w) = cx.windows().first() {
        let _ = w.update(cx, |_, window, _| window.activate_window());
        cx.activate(true);
        return;
    }
    let least = size(px(760.), px(460.));
    let screens: Vec<_> = cx.displays().iter().map(|d| d.bounds()).collect();
    let bounds = memory::Memory::load().window(least, &screens).unwrap_or_else(|| WindowBounds::Windowed(Bounds::centered(None, size(px(1080.), px(680.)), cx)));
    let _ = cx.open_window(
        WindowOptions {
            window_bounds: Some(bounds),
            titlebar: Some(TitlebarOptions { title: Some(channel::name().into()), appears_transparent: true, traffic_light_position: Some(point(px(16.), px(16.))) }),
            window_background: WindowBackgroundAppearance::Blurred,
            window_min_size: Some(least),
            show: !cfg!(feature = "drive"),
            focus: !cfg!(feature = "drive"),
            ..Default::default()
        },
        |window, cx| cx.new(|cx| ui::Root::new(window, cx)),
    );
}

/// ⌘, and the menus: also when the window is closed.
pub fn open_settings(cx: &mut App) {
    open_window(cx);
    if let Some(w) = cx.windows().first().and_then(|w| w.downcast::<ui::Root>()) {
        let _ = w.update(cx, |root, window, cx| root.open_settings(window, cx));
    }
}

fn main() {
    // A script that drives the app and has no throwaway Mac for it gets one that doesn't exist, where nothing works.
    #[cfg(feature = "drive")]
    if std::env::var_os("FIRDOCK_ROOT").is_none() {
        unsafe { std::env::set_var("FIRDOCK_ROOT", format!("{}/no-mac", channel::home())) };
    }
    match std::env::args().nth(1).as_deref() {
        Some("--update") => std::process::exit(update::command()),
        // What `firdock setup login` can't do itself, because macOS starts the program that asks for it.
        Some("--login-item") => std::process::exit(mac::login_command(std::env::args().nth(2).as_deref())),
        _ => {}
    }
    let app = Application::new().with_assets(Assets);
    app.on_reopen(open_window);
    app.run(|cx: &mut App| {
        status::dark_chrome();
        let _ = cx.text_system().add_fonts(vec![Cow::Borrowed(include_bytes!("../assets/fonts/CalSans-Regular.ttf").as_slice())]);
        commands::install(cx);
        status::install(cx);
        ui::watch_close(cx);
        // Nobody asked for a window just by logging in. What they want is that docker answers.
        if mac::opened_at_login() {
            cx.background_spawn(async { setup::engine(&["start"]) }).detach();
        } else {
            open_window(cx);
        }
        #[cfg(feature = "drive")]
        drive::install(cx);
    });
}
