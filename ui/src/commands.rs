//! What the app does from the keyboard and the Mac's menu bar.
use gpui::*;

actions!(firdock, [Quit, CloseWindow, OpenSettings, Undo, Redo, Cut, Copy, Paste, SelectAll]);

pub fn install(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-z", Undo, None),
        KeyBinding::new("shift-cmd-z", Redo, None),
        KeyBinding::new("cmd-x", Cut, None),
        KeyBinding::new("cmd-c", Copy, None),
        KeyBinding::new("cmd-v", Paste, None),
        KeyBinding::new("cmd-a", SelectAll, None),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &OpenSettings, cx| crate::open_settings(cx));
    cx.on_action(|_: &CloseWindow, cx| {
        if let Some(w) = cx.active_window() {
            let _ = w.update(cx, |_, window, _| window.remove_window());
        }
    });
    cx.set_menus(menus());
}

fn menus() -> Vec<Menu> {
    let app = crate::channel::name();
    vec![
        Menu { name: app.into(), items: vec![MenuItem::action("Settings…", OpenSettings), MenuItem::separator(), MenuItem::action("Close Window", CloseWindow), MenuItem::action(format!("Quit {app}"), Quit)] },
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::os_action("Undo", Undo, OsAction::Undo),
                MenuItem::os_action("Redo", Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", Cut, OsAction::Cut),
                MenuItem::os_action("Copy", Copy, OsAction::Copy),
                MenuItem::os_action("Paste", Paste, OsAction::Paste),
                MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
            ],
        },
    ]
}

/// A shortcut as the Mac writes it: "⇧⌘Z".
pub fn keys(k: &Keystroke) -> String {
    let m = k.modifiers;
    let held = [(m.control, "⌃"), (m.alt, "⌥"), (m.shift, "⇧"), (m.platform, "⌘")];
    let key = match k.key.as_str() {
        "backspace" => "⌫".to_string(),
        "enter" => "↩".to_string(),
        "escape" => "esc".to_string(),
        "up" => "↑".to_string(),
        "down" => "↓".to_string(),
        "left" => "←".to_string(),
        "right" => "→".to_string(),
        other => other.to_uppercase(),
    };
    held.iter().filter(|h| h.0).map(|h| h.1).collect::<String>() + &key
}

/// The shortcut of an action, if it has one.
pub fn keys_for(action: &dyn Action, window: &Window) -> Option<String> {
    Some(keys(window.bindings_for_action(action).first()?.keystrokes().first()?.inner()))
}
