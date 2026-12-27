//! What the window remembers from one time to the next: its size and place, and what was open in it.
use gpui::*;
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Memory {
    /// Left, top, width, height.
    pub bounds: Option<[f32; 4]>,
    pub zoomed: bool,
    pub section: usize,
    pub tab: usize,
    /// What was selected in each section, by the section's place.
    pub selected: Vec<Option<String>>,
    pub list_width: Option<f32>,
    /// Compose projects that are folded.
    pub folded: Vec<String>,
    pub wrap: Option<bool>,
    pub times: bool,
}

/// A test run keeps it beside its socket: several of them share one engine.
fn file() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("firdock-window-{}.json", std::process::id()));
    }
    let dir = std::env::var("FIRDOCK_UI_DRIVE").ok().and_then(|s| Some(PathBuf::from(s).parent()?.to_path_buf()));
    dir.unwrap_or_else(|| crate::channel::home().into()).join("window.json")
}

impl Memory {
    pub fn load() -> Memory {
        let read = || std::fs::read(file()).ok();
        read().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).map(|v| Memory::from_json(&v)).unwrap_or_default()
    }

    /// Blocks for a moment: call it off the UI thread, except on the way out.
    pub fn save(&self) {
        let (file, text) = (file(), self.to_json().to_string());
        let new = file.with_extension("new");
        if std::fs::write(&new, text).is_ok() {
            let _ = std::fs::rename(new, file);
        }
    }

    fn from_json(v: &Value) -> Memory {
        let number = |v: &Value| v.as_f64().filter(|n| n.is_finite()).map(|n| n as f32);
        let texts = |v: &Value| v.as_array().into_iter().flatten().map(|s| s.as_str().map(String::from)).collect::<Vec<_>>();
        let b: Vec<f32> = v["bounds"].as_array().into_iter().flatten().filter_map(number).collect();
        Memory {
            bounds: b.try_into().ok(),
            zoomed: v["zoomed"] == true,
            section: v["section"].as_u64().unwrap_or(0) as usize,
            tab: v["tab"].as_u64().unwrap_or(0) as usize,
            selected: texts(&v["selected"]),
            list_width: number(&v["list_width"]),
            folded: texts(&v["folded"]).into_iter().flatten().collect(),
            wrap: v["wrap"].as_bool(),
            times: v["times"] == true,
        }
    }

    fn to_json(&self) -> Value {
        json!({"bounds": self.bounds, "zoomed": self.zoomed, "section": self.section, "tab": self.tab, "selected": self.selected, "list_width": self.list_width, "folded": self.folded, "wrap": self.wrap, "times": self.times})
    }

    pub fn set_window(&mut self, window: &Window) {
        let (b, zoomed) = match window.window_bounds() {
            WindowBounds::Windowed(b) => (b, false),
            WindowBounds::Maximized(b) => (b, true),
            WindowBounds::Fullscreen(b) => (b, self.zoomed),
        };
        self.bounds = Some([b.origin.x.into(), b.origin.y.into(), b.size.width.into(), b.size.height.into()]);
        self.zoomed = zoomed;
    }

    /// Where to open the window: as it was, if that's still on a screen. A screen may be gone since.
    pub fn window(&self, least: Size<Pixels>, screens: &[Bounds<Pixels>]) -> Option<WindowBounds> {
        let [x, y, w, h] = self.bounds?;
        let b = Bounds::new(point(px(x), px(y)), size(px(w).max(least.width), px(h).max(least.height)));
        // Enough of its upper edge has to be there to take hold of it.
        let bar = Bounds::new(b.origin, size(b.size.width, px(30.)));
        let seen = screens.iter().any(|s| {
            let part = s.intersect(&bar);
            part.size.width >= px(120.) && part.size.height >= px(20.)
        });
        seen.then_some(if self.zoomed { WindowBounds::Maximized(b) } else { WindowBounds::Windowed(b) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn comes_back_as_it_was() {
        let m = Memory { bounds: Some([10., 20., 1200., 800.]), zoomed: false, section: 2, tab: 1, selected: vec![Some("a".into()), None], list_width: Some(260.), folded: vec!["shop".into()], wrap: Some(false), times: true };
        assert_eq!(Memory::from_json(&serde_json::from_str(&m.to_json().to_string()).unwrap()), m);
        for odd in ["null", "[]", r#"{"bounds":[1,2],"section":-1,"selected":[3],"list_width":"x"}"#] {
            let m = Memory::from_json(&serde_json::from_str(odd).unwrap());
            assert_eq!((m.bounds, m.section, m.list_width), (None, 0, None), "{odd}");
        }
    }

    #[::core::prelude::v1::test]
    fn a_window_never_opens_out_of_reach() {
        let screen = Bounds::new(point(px(0.), px(0.)), size(px(1512.), px(982.)));
        let least = size(px(760.), px(460.));
        let at = |x: f32, y: f32, w: f32| Memory { bounds: Some([x, y, w, 700.]), ..Default::default() }.window(least, &[screen]);
        assert!(matches!(at(100., 100., 900.), Some(WindowBounds::Windowed(b)) if b.size.width == px(900.)));
        assert!(matches!(at(100., 100., 10.), Some(WindowBounds::Windowed(b)) if b.size.width == least.width));
        assert!(at(3000., 100., 900.).is_none() && at(100., -400., 900.).is_none() && at(1450., 100., 900.).is_none());
        assert!(Memory::default().window(least, &[screen]).is_none());
    }
}
