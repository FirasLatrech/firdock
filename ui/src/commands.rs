//! What the app does from the keyboard and the Mac's menu bar, in one list. The window handles most of these
//! in `ui/keyboard.rs`. A menu item whose command nothing handles right now is grey.
use gpui::*;
use std::rc::Rc;

actions!(
    firdock,
    [
        About, CheckForUpdates, OpenSettings, HideApp, HideOthers, ShowAll, Quit, OpenWindow, CloseWindow, Minimize, Zoom, FullScreen, NewMachine, ImportWork, Undo, Redo, Cut, Copy, Paste, SelectAll, Find,
        Palette, Refresh, NextTab, PreviousTab, ToggleWrap, ToggleTimes, PreviousError, NextError, StartStop, Restart, OpenInBrowser, OpenShell, Delete, ReportProblem
    ]
);

// What the keys that delete, stop or restart something mean to whoever is typing: ⌘⌫ deletes to the beginning of the
// line, ⌘. interrupts what runs in a terminal, and ⇧⌘R is nothing.
actions!(typing, [DeleteToStart, Interrupt, Nothing]);

/// Shows the section at this place in the sidebar.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = firdock, no_json)]
pub struct ShowSection(pub usize);

fn bindings(cx: &App) -> Vec<KeyBinding> {
    // On a French keyboard the digits need Shift. macOS moves shortcuts to the key itself, and so does this.
    let mapper = cx.keyboard_mapper().clone();
    let key = |keys: &str, action: Box<dyn Action>| KeyBinding::load(keys, action, None, true, None, mapper.as_ref()).expect("a shortcut that can't be read");
    let mut all = vec![
        key("cmd-,", OpenSettings.boxed_clone()),
        key("cmd-h", HideApp.boxed_clone()),
        key("alt-cmd-h", HideOthers.boxed_clone()),
        key("cmd-q", Quit.boxed_clone()),
        key("cmd-0", OpenWindow.boxed_clone()),
        key("cmd-w", CloseWindow.boxed_clone()),
        key("cmd-m", Minimize.boxed_clone()),
        key("ctrl-cmd-f", FullScreen.boxed_clone()),
        key("cmd-z", Undo.boxed_clone()),
        key("shift-cmd-z", Redo.boxed_clone()),
        key("cmd-x", Cut.boxed_clone()),
        key("cmd-c", Copy.boxed_clone()),
        key("cmd-v", Paste.boxed_clone()),
        key("cmd-a", SelectAll.boxed_clone()),
        key("cmd-f", Find.boxed_clone()),
        key("cmd-k", Palette.boxed_clone()),
        key("cmd-r", Refresh.boxed_clone()),
        key("ctrl-tab", NextTab.boxed_clone()),
        key("ctrl-shift-tab", PreviousTab.boxed_clone()),
        key("alt-cmd-up", PreviousError.boxed_clone()),
        key("alt-cmd-down", NextError.boxed_clone()),
        key("cmd-.", StartStop.boxed_clone()),
        key("shift-cmd-r", Restart.boxed_clone()),
        key("cmd-o", OpenInBrowser.boxed_clone()),
        key("cmd-t", OpenShell.boxed_clone()),
        key("cmd-backspace", Delete.boxed_clone()),
    ];
    all.extend((0..9).map(|i| key(&format!("cmd-{}", i + 1), ShowSection(i).boxed_clone())));
    // A shortcut is heard before the field that has the keyboard, so there these need a meaning of their own. A field
    // and a terminal have to use them up, or the menu bar would take them. The menus and the palette still do it.
    let typing = Rc::new(KeyBindingContextPredicate::parse("TextInput || Terminal").expect("a place that can't be read"));
    let typed = |keys: &str, action: Box<dyn Action>| KeyBinding::load(keys, action, Some(typing.clone()), true, None, mapper.as_ref()).expect("a shortcut that can't be read");
    all.extend([typed("cmd-backspace", DeleteToStart.boxed_clone()), typed("cmd-.", Interrupt.boxed_clone()), typed("shift-cmd-r", Nothing.boxed_clone())]);
    all
}

pub fn install(cx: &mut App) {
    cx.bind_keys(bindings(cx));
    cx.on_keyboard_layout_change(|cx| {
        cx.clear_key_bindings();
        cx.bind_keys(bindings(cx));
        cx.set_menus(menus());
    })
    .detach();
    // Once the window that heard the key can be reached again.
    cx.on_action(|_: &Quit, cx| cx.defer(crate::ui::quit));
    cx.on_should_quit(crate::ui::asked_to_quit);
    cx.on_action(|_: &OpenSettings, cx| cx.defer(crate::open_settings));
    cx.on_action(|_: &ReportProblem, cx| cx.defer(crate::ui::report_problem));
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &About, _| crate::mac::about());
    cx.on_action(|_: &OpenWindow, cx| crate::open_window(cx));
    in_window(cx, |_: &CloseWindow, window| window.remove_window());
    in_window(cx, |_: &Minimize, window| window.minimize_window());
    in_window(cx, |_: &Zoom, window| window.zoom_window());
    in_window(cx, |_: &FullScreen, window| window.toggle_fullscreen());
    cx.set_menus(menus());
}

/// Does something to the window itself. The action comes while the window is busy handling a key or a menu, and it
/// can't be reached a second time then, so it waits until that's over.
fn in_window<A: Action>(cx: &mut App, f: impl Fn(&A, &mut Window) + 'static) {
    let f = Rc::new(f);
    cx.on_action(move |a: &A, cx| {
        let (f, a) = (f.clone(), a.boxed_clone());
        cx.defer(move |cx| {
            if let (Some(w), Some(a)) = (cx.active_window().or(cx.windows().first().copied()), a.as_any().downcast_ref::<A>()) {
                let _ = w.update(cx, |_, window, _| f(a, window));
            }
        });
    });
}

fn menus() -> Vec<Menu> {
    let app = crate::channel::name();
    let menu = |name: &str, items| Menu { name: name.to_string().into(), items };
    let mut view: Vec<MenuItem> = crate::ui::section_names().into_iter().enumerate().map(|(i, name)| MenuItem::action(name, ShowSection(i))).collect();
    view.extend([
        MenuItem::separator(),
        MenuItem::action("Search Everything…", Palette),
        MenuItem::separator(),
        MenuItem::action("Next Tab", NextTab),
        MenuItem::action("Previous Tab", PreviousTab),
        MenuItem::separator(),
        MenuItem::action("Wrap Long Lines", ToggleWrap),
        MenuItem::action("Show Times", ToggleTimes),
        MenuItem::action("Previous Error", PreviousError),
        MenuItem::action("Next Error", NextError),
        MenuItem::separator(),
        MenuItem::action("Refresh", Refresh),
        MenuItem::action("Enter Full Screen", FullScreen),
    ]);
    vec![
        menu(
            app,
            vec![
                MenuItem::action(format!("About {app}"), About),
                MenuItem::action("Check for Updates…", CheckForUpdates),
                MenuItem::separator(),
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action(format!("Hide {app}"), HideApp),
                MenuItem::action("Hide Others", HideOthers),
                MenuItem::action("Show All", ShowAll),
                MenuItem::separator(),
                MenuItem::action(format!("Quit {app}"), Quit),
            ],
        ),
        menu("File", vec![MenuItem::action("New Machine…", NewMachine), MenuItem::action("Import…", ImportWork), MenuItem::separator(), MenuItem::action("Close Window", CloseWindow)]),
        menu(
            "Edit",
            vec![
                MenuItem::os_action("Undo", Undo, OsAction::Undo),
                MenuItem::os_action("Redo", Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", Cut, OsAction::Cut),
                MenuItem::os_action("Copy", Copy, OsAction::Copy),
                MenuItem::os_action("Paste", Paste, OsAction::Paste),
                MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
                MenuItem::separator(),
                MenuItem::action("Filter", Find),
            ],
        ),
        menu("View", view),
        menu(
            "Actions",
            vec![
                MenuItem::action("Start or Stop", StartStop),
                MenuItem::action("Restart", Restart),
                MenuItem::separator(),
                MenuItem::action("Open in Browser", OpenInBrowser),
                MenuItem::action("Open Terminal", OpenShell),
                MenuItem::separator(),
                MenuItem::action("Delete…", Delete),
            ],
        ),
        // macOS adds what every Window menu has.
        menu("Window", vec![MenuItem::action("Minimize", Minimize), MenuItem::action("Zoom", Zoom), MenuItem::separator(), MenuItem::action(app, OpenWindow)]),
        menu("Help", vec![MenuItem::action("Report a Problem…", ReportProblem)]),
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
        "tab" => "⇥".to_string(),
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

#[cfg(test)]
mod tests {
    use super::*;

    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn every_shortcut_is_in_the_menu_bar() {
        let app = TestAppContext::single();
        app.update(|cx| {
            let mut listed: Vec<Box<dyn Action>> = Vec::new();
            for m in menus() {
                assert!(!m.items.is_empty() && !m.name.is_empty());
                listed.extend(m.items.into_iter().filter_map(|i| if let MenuItem::Action { action, .. } = i { Some(action) } else { None }));
            }
            let mut keys_used = Vec::new();
            for b in bindings(cx).into_iter().filter(|b| b.predicate().is_none()) {
                let keys = keys(b.keystrokes()[0].inner());
                assert!(!keys_used.contains(&keys), "{keys} means two things");
                keys_used.push(keys.clone());
                // Sections past the last one have a key but no menu item.
                let spare = b.action().as_any().downcast_ref::<ShowSection>().is_some_and(|s| s.0 >= crate::ui::section_names().len());
                assert!(spare || listed.iter().any(|a| a.partial_eq(b.action())), "{keys} isn't in a menu");
            }
        });
    }

    /// Through the window's own keys, because that's when it can't be reached directly.
    #[::core::prelude::v1::test]
    fn the_window_closes_with_its_key() {
        struct Empty(FocusHandle);
        impl Render for Empty {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().track_focus(&self.0)
            }
        }
        let mut app = TestAppContext::single();
        app.update(install);
        let (_, cx) = app.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus);
            Empty(focus)
        });
        assert_eq!(cx.update(|_, cx| cx.windows().len()), 1);
        cx.simulate_keystrokes("cmd-w");
        assert_eq!(cx.cx.windows().len(), 0, "⌘W didn't close the window");
    }

    /// ⌘⌫ in a field once asked to delete the container that was open, and the next space said yes.
    #[::core::prelude::v1::test]
    fn no_key_deletes_or_stops_anything_while_typing() {
        use crate::input::TextInput;
        use std::cell::Cell;
        struct Page(Entity<TextInput>, Rc<Cell<usize>>);
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let done = || {
                    let done = self.1.clone();
                    move || done.set(done.get() + 1)
                };
                let (delete, stop, restart) = (done(), done(), done());
                div().on_action(move |_: &Delete, _, _| delete()).on_action(move |_: &StartStop, _, _| stop()).on_action(move |_: &Restart, _, _| restart()).child(self.0.clone())
            }
        }
        let mut app = TestAppContext::single();
        app.update(install);
        let done = Rc::new(Cell::new(0));
        let (page, cx) = app.add_window_view(|window, cx| {
            let field = cx.new(|cx| TextInput::search("Filter", cx));
            field.update(cx, |f, cx| f.enter(window, cx));
            Page(field, done.clone())
        });
        let value = |cx: &mut VisualTestContext| cx.update(|_, cx| page.read(cx).0.read(cx).value.clone());
        cx.run_until_parked();
        cx.simulate_input("some words");
        cx.simulate_keystrokes("alt-left cmd-backspace");
        assert_eq!(value(cx), "words");
        cx.simulate_keystrokes("cmd-backspace cmd-. shift-cmd-r");
        assert_eq!(value(cx), "words");
        cx.simulate_keystrokes("cmd-right cmd-backspace cmd-backspace");
        assert_eq!((value(cx).as_str(), done.get()), ("", 0));
        // Chosen in the palette or in a menu, it's meant.
        cx.dispatch_action(Delete);
        assert_eq!(done.get(), 1);
    }

    #[::core::prelude::v1::test]
    fn shortcuts_are_written_like_the_mac_does() {
        let k = |s: &str| keys(&Keystroke::parse(s).unwrap());
        assert_eq!([k("shift-cmd-z"), k("cmd-backspace"), k("ctrl-alt-cmd-up"), k("cmd-1")], ["⇧⌘Z", "⌘⌫", "⌃⌥⌘↑", "⌘1"]);
    }
}
