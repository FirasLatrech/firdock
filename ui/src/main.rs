#![allow(unexpected_cfgs)] // objc 0.2 macros
mod compose;
mod data;
mod docker;
#[cfg(feature = "drive")]
mod drive;
mod input;
mod keys;
mod logos;
mod logs;
mod mac;
mod pull;
mod run;
mod status;
mod terminal;
mod ui;
mod update;
mod work;
#[path = "../../common/channel.rs"]
pub mod channel;

use gpui::*;
use std::borrow::Cow;

actions!(firdock, [Quit, CloseWindow]);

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
    "activity", "alert", "arrow_left", "box", "check", "chevron_down", "chevron_right", "close", "copy", "delete", "drive", "filter", "folder",
    "globe", "layers", "loading", "logo", "monitor", "note", "play", "plug", "plus", "refresh", "search", "settings", "shell", "stop", "x",
    "clean", "download", "more", "pause", "upload"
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
    let bounds = Bounds::centered(None, size(px(1080.), px(680.)), cx);
    let _ = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some(channel::name().into()), appears_transparent: true, traffic_light_position: Some(point(px(16.), px(16.))) }),
            window_background: WindowBackgroundAppearance::Blurred,
            window_min_size: Some(size(px(760.), px(460.))),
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
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-w", CloseWindow, None),
            KeyBinding::new("cmd-c", terminal::Copy, Some("Terminal")),
            KeyBinding::new("cmd-v", terminal::Paste, Some("Terminal")),
            KeyBinding::new("cmd-v", terminal::Paste, Some("TextInput")),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &CloseWindow, cx| {
            if let Some(w) = cx.active_window() {
                let _ = w.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.set_menus(vec![Menu { name: channel::name().into(), items: vec![MenuItem::action("Close Window", CloseWindow), MenuItem::action(format!("Quit {}", channel::name()), Quit)] }]);
        if !cfg!(feature = "drive") {
            status::install(cx);
        }
        open_window(cx);
        #[cfg(feature = "drive")]
        drive::install(cx);
    });
}
