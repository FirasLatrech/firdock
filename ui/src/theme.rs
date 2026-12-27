//! The app's colours, Firkit's dark palette. Text keeps enough contrast everywhere it's used: see the test.
use gpui::*;

pub fn bg() -> Rgba { rgb(0x16161a) }
pub fn surface(a: f32) -> Hsla { Hsla::from(rgb(0x17171c)).opacity(a) }
pub fn card() -> Rgba { rgb(0x1e1e24) }
pub fn border() -> Rgba { rgb(0x26262c) }
pub fn text() -> Rgba { rgb(0xe6e6ea) }
/// What explains something: labels, counts, a row's second line.
pub fn muted() -> Rgba { rgb(0x9a9aa5) }
/// Hints that nobody has to read: placeholders, small icons.
pub fn faint() -> Rgba { rgb(0x7c7c87) }
pub fn accent() -> Rgba { rgb(0xd97757) }
/// Text on the accent colour.
pub fn on_accent() -> Rgba { rgb(0x16161a) }
pub fn green() -> Rgba { rgb(0x8fd18a) }
pub fn red() -> Rgba { rgb(0xf2777a) }
pub fn amber() -> Rgba { rgb(0xf5c66d) }
pub fn blue() -> Rgba { rgb(0x7fb4e6) }
/// Behind selected text.
pub fn selection() -> Rgba { rgb(0x3a4a6b) }
pub fn white(a: f32) -> Hsla { hsla(0., 0., 1., a) }

#[cfg(test)]
mod tests {
    use super::*;

    fn over(top: Rgba, a: f32, under: Rgba) -> Rgba {
        let mix = |t: f32, u: f32| t * a + u * (1. - a);
        Rgba { r: mix(top.r, under.r), g: mix(top.g, under.g), b: mix(top.b, under.b), a: 1. }
    }

    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let light = |c: Rgba| {
            let l = |v: f32| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
            0.2126 * l(c.r) + 0.7152 * l(c.g) + 0.0722 * l(c.b)
        };
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn text_can_be_read() {
        let selected = |under| over(rgb(0xffffff), 0.08, under);
        // The sidebar lets some of the blurred desktop through. This is a light one, darkened as macOS does.
        let sidebar = over(rgb(0x17171c), 0.82, rgb(0x4a4a4e));
        for (name, under) in [("window", bg()), ("card", card()), ("sidebar", sidebar), ("selected row", selected(bg())), ("selected section", selected(sidebar))] {
            assert!(contrast(text(), under) >= 7., "text on the {name}: {}", contrast(text(), under));
            for (what, c) in [("muted", muted()), ("green", green()), ("red", red()), ("amber", amber()), ("blue", blue())] {
                assert!(contrast(c, under) >= 4.5, "{what} on the {name}: {}", contrast(c, under));
            }
            assert!(contrast(faint(), under) >= 3., "faint on the {name}: {}", contrast(faint(), under));
        }
        assert!(contrast(on_accent(), accent()) >= 4.5 && contrast(text(), selection()) >= 4.5);
    }
}
