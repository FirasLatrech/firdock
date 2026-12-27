#![allow(unexpected_cfgs)] // objc 0.2 macros
mod cleanup;
mod commands;
mod compose;
mod data;
mod docker;
#[cfg(feature = "drive")]
mod drive;
mod explain;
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
mod pane;
mod pull;
mod recreate;
mod run;
mod status;
mod terminal;
mod theme;
mod transfer;
mod ui;
mod update;
mod work;
#[path = "../../common/channel.rs"]
pub mod channel;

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
    "drive", "filter", "folder", "globe", "layers", "loading", "logo", "monitor", "more", "note", "pause", "play", "plug", "plus", "refresh",
    "search", "settings", "shell", "stop", "upload", "x"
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

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--update") {
        std::process::exit(update::command());
    }
    let app = Application::new().with_assets(Assets);
    app.on_reopen(open_window);
    app.run(|cx: &mut App| {
        status::dark_chrome();
        let _ = cx.text_system().add_fonts(vec![Cow::Borrowed(include_bytes!("../assets/fonts/CalSans-Regular.ttf").as_slice())]);
        commands::install(cx);
        if !cfg!(feature = "drive") {
            status::install(cx);
        }
        open_window(cx);
        #[cfg(feature = "drive")]
        drive::install(cx);
    });
}
