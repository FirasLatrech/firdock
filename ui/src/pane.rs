//! Lines of fixed-width text that can be selected, copied, wrapped, filtered and scrolled, however many there
//! are: a container's log, a file, the details of an error. Only what's in view is drawn. Where everything else
//! is follows from how many letters it has, so nothing needs to be laid out for that.
use crate::commands::{Copy, SelectAll};
use crate::lines::{self, About, Level, Line, Lines, Style as Look, BLOCK};
use crate::menu::{self, At, Item};
use crate::theme;
use gpui::prelude::*;
use gpui::*;
use std::ops::Range;

const SIZE: f32 = 11.5;
const ROW: f32 = 17.;
/// Between two lines, and above the first and below the last one.
const GAP: f32 = 3.;
const EDGE: f32 = 6.;
const PAD: f32 = 12.;
const BAR: f32 = 10.;
const THUMB: f32 = 30.;
const CLOCK: f32 = 64.;
const TAG: f32 = 44.;
/// More errors than this aren't marked beside the scroll bar.
const MARKS: usize = 60;
/// Longer lines aren't searched for JSON to colour.
const COLOURED: usize = 16 * 1024;
/// So many letters of a line are read out.
const READ: usize = 1000;

#[derive(Clone, Copy, PartialEq)]
pub enum Gutter {
    None,
    Numbers,
    /// The time, the container and the level of each line, as far as wanted.
    Log,
}

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Keep {
    #[default]
    All,
    Warnings,
    Errors,
}

impl Keep {
    fn passes(self, a: &About) -> bool {
        match self {
            Keep::All => true,
            Keep::Warnings => matches!(a.level, Level::Warn | Level::Error),
            Keep::Errors => a.level == Level::Error,
        }
    }
}

/// The view was scrolled to its first line, so earlier ones are wanted if there are any.
pub struct Top;
impl EventEmitter<Top> for Pane {}

/// A place in the text: the line, counted from the very first one there was, and the byte in it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Place {
    line: u64,
    byte: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Grip {
    /// Selecting, from this to this, by letters, words or lines.
    Text(Place, Place, usize),
    /// The scroll bar's thumb, held this far from its top.
    Thumb(f32),
    /// The one below, for lines that aren't wrapped.
    Side(f32),
}

type Extra = Box<dyn Fn(&Pane, usize, &mut Window, &mut App) -> Vec<Item>>;

pub struct Pane {
    pub focus: FocusHandle,
    lines: Lines,
    gutter: Gutter,
    wrap: bool,
    clock: bool,
    /// The containers the lines come from, when there are several, with their colours.
    names: Vec<(SharedString, u32)>,
    needle: String,
    keep: Keep,
    /// The lines the filter lets through. None is all of them.
    shown: Option<Vec<u32>>,
    /// The rows in each `BLOCK` of shown lines, at this many columns. 0 columns: not wrapped.
    rows: Vec<u32>,
    cols: usize,
    /// The first line in view and how far it's scrolled out. None: the end is in view, and stays in view.
    top: Option<(u64, f32)>,
    left: f32,
    selected: Option<(Place, Place)>,
    grip: Option<Grip>,
    /// The error that was jumped to.
    marked: Option<u64>,
    /// The first errors, by their place since the beginning, to mark them beside the scroll bar.
    errors: Vec<u64>,
    pub unseen: usize,
    bounds: Bounds<Pixels>,
    cell: f32,
    extra: Option<Extra>,
}

fn font_of(look: &Look) -> Font {
    let mut f = font("Menlo");
    f.features = FontFeatures::disable_ligatures();
    if look.bold {
        f.weight = FontWeight::BOLD;
    }
    if look.italic {
        f.style = FontStyle::Italic;
    }
    f
}

impl Pane {
    pub fn new(gutter: Gutter, cx: &mut Context<Self>) -> Self {
        Pane {
            focus: cx.focus_handle().tab_stop(true),
            lines: Lines::default(),
            gutter,
            wrap: true,
            clock: false,
            names: Vec::new(),
            needle: String::new(),
            keep: Keep::All,
            shown: None,
            rows: Vec::new(),
            cols: 0,
            top: Some((0, 0.)),
            left: 0.,
            selected: None,
            grip: None,
            marked: None,
            errors: Vec::new(),
            unseen: 0,
            bounds: Bounds::default(),
            cell: 7.,
            extra: None,
        }
    }

    /// Items for the menu of a right click, given the line it's on.
    pub fn extra_items(&mut self, f: impl Fn(&Pane, usize, &mut Window, &mut App) -> Vec<Item> + 'static) {
        self.extra = Some(Box::new(f));
    }

    pub fn lines(&self) -> &Lines {
        &self.lines
    }

    /// Shows other lines, from the first one, or from the end and following it.
    pub fn show(&mut self, lines: Lines, follow: bool, cx: &mut Context<Self>) {
        self.lines = lines;
        self.top = if follow { None } else { Some((self.lines.dropped, 0.)) };
        (self.left, self.selected, self.grip, self.marked, self.unseen) = (0., None, None, None, 0);
        self.errors.clear();
        self.note_errors(0);
        self.refilter();
        cx.notify();
    }

    pub fn set_names(&mut self, names: Vec<(SharedString, u32)>) {
        self.names = names;
        self.cols = usize::MAX;
    }

    pub fn append(&mut self, more: &Lines, keep: usize, bytes: usize, cx: &mut Context<Self>) {
        let first = self.lines.len();
        self.lines.append(more);
        self.note_errors(first);
        let mut added = more.len();
        if let Some(shown) = self.shown.as_mut() {
            let (needle, keep) = (&self.needle, self.keep);
            let new = self.lines.matching(first, needle, |a| keep.passes(a));
            added = new.len();
            shown.extend(new);
        }
        self.measure(self.count() - added);
        if self.top.is_some() {
            self.unseen += added;
        }
        if self.lines.trim(keep, bytes) > 0 {
            self.refilter();
            let first = self.lines.dropped;
            self.errors.retain(|l| *l >= first);
            self.top = self.top.map(|(l, off)| if l < first { (first, 0.) } else { (l, off) });
            self.selected = self.selected.filter(|(a, b)| a.line.min(b.line) >= first);
        }
        if added > 0 || self.lines.dropped > 0 {
            cx.notify();
        }
    }

    pub fn filter(&mut self, needle: &str, keep: Keep, cx: &mut Context<Self>) {
        if self.needle == needle && self.keep == keep {
            return;
        }
        (self.needle, self.keep) = (needle.to_string(), keep);
        self.refilter();
        // The end is what's of interest in a log. A file stays where it is, as far as it can.
        if self.gutter == Gutter::Log {
            self.follow(cx);
        }
        self.marked = None;
        cx.notify();
    }

    pub fn set_wrap(&mut self, on: bool, cx: &mut Context<Self>) {
        (self.wrap, self.left) = (on, 0.);
        cx.notify();
    }

    pub fn set_clock(&mut self, on: bool, cx: &mut Context<Self>) {
        self.clock = on;
        cx.notify();
    }

    /// How wide it was last drawn.
    pub fn width(&self) -> f32 {
        self.bounds.size.width.into()
    }

    pub fn wraps(&self) -> bool {
        self.wrap
    }

    pub fn has_clock(&self) -> bool {
        self.clock
    }

    pub fn is_following(&self) -> bool {
        self.top.is_none()
    }

    pub fn follow(&mut self, cx: &mut Context<Self>) {
        (self.top, self.unseen, self.marked) = (None, 0, None);
        cx.notify();
    }

    /// How many lines the filter lets through.
    pub fn count(&self) -> usize {
        self.shown.as_ref().map_or(self.lines.len(), Vec::len)
    }

    fn nth(&self, i: usize) -> usize {
        self.shown.as_ref().map_or(i, |s| s[i] as usize)
    }

    /// Where a line is among the shown ones, or the next one that is.
    fn index_of(&self, line: u64) -> usize {
        let i = line.saturating_sub(self.lines.dropped) as usize;
        self.shown.as_ref().map_or(i.min(self.lines.len()), |s| s.partition_point(|l| (*l as usize) < i))
    }

    fn note_errors(&mut self, from: usize) {
        for i in from..self.lines.len() {
            if self.errors.len() > MARKS {
                return;
            }
            let a = self.lines.line(i).about;
            if a.level == Level::Error && a.says {
                self.errors.push(self.lines.dropped + i as u64);
            }
        }
    }

    /// Where a line is among the shown ones, if it is.
    fn shown_at(&self, line: u64) -> Option<usize> {
        let i = line.checked_sub(self.lines.dropped)? as usize;
        self.shown.as_ref().map_or(Some(i), |s| s.binary_search(&(i as u32)).ok())
    }

    fn refilter(&mut self) {
        let keep = self.keep;
        self.shown = (!self.needle.is_empty() || keep != Keep::All).then(|| self.lines.matching(0, &self.needle, |a| keep.passes(a)));
        self.measure(0);
    }

    /// Adds up the rows again, from this shown line on.
    fn measure(&mut self, from: usize) {
        let first = from / BLOCK;
        self.rows.truncate(first);
        for start in (first * BLOCK..self.count()).step_by(BLOCK) {
            let end = (start + BLOCK).min(self.count());
            let rows = if self.cols == 0 { end - start } else { (start..end).map(|i| lines::rows(&self.lines.line(self.nth(i)), self.cols)).sum() };
            self.rows.push(rows as u32);
        }
    }

    fn rows_at(&self, i: usize) -> usize {
        if self.cols == 0 { 1 } else { lines::rows(&self.lines.line(self.nth(i)), self.cols) }
    }

    // Millions of pixels, so more precise than what's drawn with.
    fn height(rows: usize, lines: usize) -> f64 {
        rows as f64 * ROW as f64 + lines as f64 * GAP as f64
    }

    fn total(&self) -> f64 {
        Self::height(self.rows.iter().map(|r| *r as usize).sum(), self.count()) + 2. * EDGE as f64
    }

    /// Where a shown line begins, from the top of all of them.
    fn y_of(&self, i: usize) -> f64 {
        let b = i / BLOCK;
        let before: usize = self.rows[..b.min(self.rows.len())].iter().map(|r| *r as usize).sum();
        Self::height(before + (b * BLOCK..i).map(|i| self.rows_at(i)).sum::<usize>(), i) + EDGE as f64
    }

    /// The shown line at a height, and how far into it that is.
    fn at_y(&self, y: f64) -> (usize, f32) {
        let mut left = (y - EDGE as f64).max(0.);
        let mut i = 0;
        for rows in &self.rows {
            let lines = (self.count() - i).min(BLOCK);
            let h = Self::height(*rows as usize, lines);
            if left < h || i + lines >= self.count() {
                break;
            }
            left -= h;
            i += BLOCK;
        }
        while i + 1 < self.count() {
            let h = Self::height(self.rows_at(i), 1);
            if left < h {
                break;
            }
            left -= h;
            i += 1;
        }
        (i, left as f32)
    }

    fn view(&self) -> f64 {
        f32::from(self.bounds.size.height) as f64
    }

    fn furthest(&self) -> f64 {
        (self.total() - self.view()).max(0.)
    }

    fn scrolled(&self) -> f64 {
        match self.top {
            Some((line, off)) if self.count() > 0 => (self.y_of(self.index_of(line).min(self.count() - 1)) - EDGE as f64 + off as f64).clamp(0., self.furthest()),
            Some(_) => 0.,
            None => self.furthest(),
        }
    }

    fn scroll_to(&mut self, y: f64, cx: &mut Context<Self>) {
        let before = self.scrolled();
        if y >= self.furthest() - 0.5 && self.gutter == Gutter::Log {
            (self.top, self.unseen) = (None, 0);
        } else if self.count() > 0 {
            let y = y.clamp(0., self.furthest());
            let (i, off) = self.at_y(y + EDGE as f64);
            self.top = Some((self.lines.dropped + self.nth(i) as u64, off));
            if y <= 0. && before > 0. {
                cx.emit(Top);
            }
        }
        cx.notify();
    }

    fn scroll_by(&mut self, dy: f64, cx: &mut Context<Self>) {
        self.scroll_to(self.scrolled() + dy, cx);
    }

    /// Brings a shown line into view, in the middle if it isn't.
    fn reveal(&mut self, i: usize, cx: &mut Context<Self>) {
        let (y, h, at) = (self.y_of(i), Self::height(self.rows_at(i), 1), self.scrolled());
        if y < at || y + h > at + self.view() {
            self.scroll_to(y - (self.view() - h) / 2., cx);
        }
        cx.notify();
    }

    /// Goes to the error before or after the one that's marked, or what's in view. Returns whether there is one.
    pub fn jump(&mut self, back: bool, cx: &mut Context<Self>) -> bool {
        let error = |i: &usize| {
            let a = self.lines.line(self.nth(*i)).about;
            a.level == Level::Error && a.says
        };
        let n = self.count();
        let hit = match (self.marked.map(|l| self.index_of(l)), back) {
            (Some(at), true) => (0..at.min(n)).rev().find(error),
            (Some(at), false) => (at + 1..n).find(error),
            // The first jump goes up from the end of what's in view: the last thing that went wrong.
            (None, true) => (0..self.at_y(self.scrolled() + self.view()).0.saturating_add(1).min(n)).rev().find(error),
            (None, false) => (self.at_y(self.scrolled() + EDGE as f64).0..n).find(error),
        };
        // Round to the other end when there are no more.
        let Some(i) = hit.or_else(|| if back { (0..n).rev().find(error) } else { (0..n).find(error) }) else { return false };
        let line = self.lines.dropped + self.nth(i) as u64;
        if self.top.is_none() {
            // Stay here while more comes in.
            let (first, off) = self.at_y(self.scrolled() + EDGE as f64);
            self.top = Some((self.lines.dropped + self.nth(first) as u64, off));
        }
        self.marked = Some(line);
        self.reveal(i, cx);
        true
    }

    /// Where the line at the top of the old lines is among the new ones, to go on reading there.
    pub fn keep_place(&mut self, line: usize, cx: &mut Context<Self>) {
        self.top = Some((self.lines.dropped + line as u64, 0.));
        cx.notify();
    }

    fn range(&self) -> Option<(Place, Place)> {
        self.selected.map(|(a, b)| (a.min(b), a.max(b))).filter(|(a, b)| a != b)
    }

    pub fn selection(&self) -> Option<String> {
        let (from, to) = self.range()?;
        let mut out = String::new();
        for i in self.index_of(from.line)..self.count() {
            let line = self.lines.dropped + self.nth(i) as u64;
            if line > to.line {
                break;
            }
            let text = self.lines.line(self.nth(i)).text;
            let start = if line == from.line { from.byte } else { 0 };
            let end = if line == to.line { to.byte } else { text.len() };
            if !out.is_empty() || line > from.line && i > self.index_of(from.line) {
                out.push('\n');
            }
            out.push_str(&text[start.min(text.len())..end.min(text.len())]);
        }
        Some(out)
    }

    /// Every line the filter lets through.
    pub fn all_text(&self) -> String {
        let mut out = String::new();
        for i in 0..self.count() {
            out.push_str(self.lines.line(self.nth(i)).text);
            out.push('\n');
        }
        out
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.selection() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(last) = self.count().checked_sub(1) {
            let line = |i: usize| self.lines.dropped + self.nth(i) as u64;
            self.selected = Some((Place { line: line(0), byte: 0 }, Place { line: line(last), byte: self.lines.line(self.nth(last)).text.len() }));
            cx.notify();
        }
    }

    fn gutter_width(&self) -> f32 {
        match self.gutter {
            Gutter::None => 0.,
            Gutter::Numbers => (self.lines.len().max(100).ilog10() + 1) as f32 * self.cell + 14.,
            Gutter::Log => TAG + if self.clock { CLOCK } else { 0. } + self.names_width(),
        }
    }

    fn names_width(&self) -> f32 {
        if self.names.is_empty() { 0. } else { self.names.iter().map(|n| n.0.chars().count()).max().unwrap_or(0).min(14) as f32 * self.cell + 12. }
    }

    fn text_left(&self) -> f32 {
        PAD + self.gutter_width()
    }

    fn text_width(&self) -> f32 {
        (f32::from(self.bounds.size.width) - self.text_left() - BAR).max(self.cell * 8.)
    }

    /// The place at a point. `inside`: the letter it's on, rather than the nearest gap between two.
    fn place_at(&self, p: Point<Pixels>, inside: bool) -> Option<Place> {
        if self.count() == 0 {
            return None;
        }
        let (i, off) = self.at_y(self.scrolled() + f32::from(p.y - self.bounds.top()) as f64);
        let line = self.lines.line(self.nth(i));
        let x = f32::from(p.x - self.bounds.left()) - self.text_left() + self.left;
        let col = (x / self.cell + if inside { 0. } else { 0.5 }).max(0.) as usize;
        let mut starts = vec![0];
        if self.cols > 0 {
            lines::breaks(&line, self.cols, |at| starts.push(at));
        }
        let row = ((off / ROW) as usize).min(starts.len() - 1);
        let end = starts.get(row + 1).copied().unwrap_or(line.text.len());
        let row_text = &line.text[starts[row]..end];
        let byte = if line.simple() { col.min(row_text.len()) } else { lines::cells(row_text).find(|(_, c)| if inside { c.end > col } else { (c.start + c.end) as f32 / 2. >= col as f32 }).map_or(row_text.len(), |(b, _)| b.start) };
        Some(Place { line: self.lines.dropped + self.nth(i) as u64, byte: starts[row] + byte })
    }

    /// What one, two or three clicks take at a point.
    fn unit_at(&self, p: Point<Pixels>, clicks: usize) -> Option<(Place, Place)> {
        if clicks == 1 {
            return self.place_at(p, false).map(|a| (a, a));
        }
        let at = self.place_at(p, true)?;
        let text = self.lines.line((at.line - self.lines.dropped) as usize).text;
        let r = if clicks == 2 { word_at(text, at.byte) } else { 0..text.len() };
        Some((Place { byte: r.start, ..at }, Place { byte: r.end, ..at }))
    }

    fn thumb(&self) -> Option<(f32, f32)> {
        let (view, total) = (self.view(), self.total());
        if total <= view || view <= 0. {
            return None;
        }
        let h = (view * view / total).max(THUMB as f64).min(view);
        Some(((self.scrolled() / self.furthest() * (view - h)) as f32, h as f32))
    }

    fn side_thumb(&self) -> Option<(f32, f32)> {
        let (view, total) = (self.text_width(), self.lines.widest as f32 * self.cell);
        (!self.wrap && total > view).then(|| {
            let w = (view * view / total).max(THUMB).min(view);
            (self.left / (total - view) * (view - w), w)
        })
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let p = e.position - self.bounds.origin;
        if let Some((top, h)) = self.thumb().filter(|_| p.x > self.bounds.size.width - px(BAR)) {
            let y = f32::from(p.y);
            // Beside the thumb: it jumps there.
            self.grip = Some(Grip::Thumb(if y >= top && y < top + h { y - top } else { h / 2. }));
            return self.dragged(e.position, cx);
        }
        if let Some((left, w)) = self.side_thumb().filter(|_| p.y > self.bounds.size.height - px(BAR)) {
            let x = f32::from(p.x) - self.text_left();
            self.grip = Some(Grip::Side(if x >= left && x < left + w { x - left } else { w / 2. }));
            return self.dragged(e.position, cx);
        }
        let Some((from, to)) = self.unit_at(e.position, e.click_count) else { return };
        match self.selected.filter(|_| e.modifiers.shift) {
            Some((anchor, _)) => {
                self.grip = Some(Grip::Text(anchor, anchor, 1));
                self.dragged(e.position, cx);
            }
            None => {
                self.selected = Some((from, to));
                self.grip = Some(Grip::Text(from, to, e.click_count));
            }
        }
        cx.notify();
    }

    fn dragged(&mut self, p: Point<Pixels>, cx: &mut Context<Self>) {
        match self.grip {
            Some(Grip::Text(from, to, clicks)) => {
                if let Some((a, b)) = self.unit_at(p, clicks) {
                    self.selected = Some(if a < from { (to, a) } else { (from, b.max(to)) });
                }
            }
            Some(Grip::Thumb(held)) => {
                if let Some((_, h)) = self.thumb() {
                    let at = f32::from(p.y - self.bounds.top()) - held;
                    self.scroll_to(at as f64 / (self.view() - h as f64).max(1.) * self.furthest(), cx);
                }
            }
            Some(Grip::Side(held)) => {
                if let Some((_, w)) = self.side_thumb() {
                    let at = f32::from(p.x - self.bounds.left()) - self.text_left() - held;
                    self.scroll_side(at / (self.text_width() - w).max(1.) * (self.lines.widest as f32 * self.cell - self.text_width()));
                }
            }
            None => {}
        }
        cx.notify();
    }

    fn scroll_side(&mut self, to: f32) {
        self.left = to.min(self.lines.widest as f32 * self.cell + self.cell - self.text_width()).max(0.);
    }

    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.grip = None;
    }

    fn wheel(&mut self, e: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let d = e.delta.pixel_delta(px(ROW));
        let (dx, dy) = if e.modifiers.shift && d.x == px(0.) { (d.y, px(0.)) } else { (d.x, d.y) };
        if !self.wrap && dx.abs() > dy.abs() {
            self.scroll_side(self.left - f32::from(dx));
            cx.notify();
        } else if dy != px(0.) {
            self.scroll_by(-f32::from(dy) as f64, cx);
        }
    }

    fn key_down(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let m = e.keystroke.modifiers;
        let page = (self.view() - ROW as f64 * 2.).max(ROW as f64);
        match e.keystroke.key.as_str() {
            "up" if m.platform => self.scroll_to(0., cx),
            "down" if m.platform => self.scroll_to(f64::MAX, cx),
            "up" if !m.modified() => self.scroll_by(-(ROW + GAP) as f64, cx),
            "down" if !m.modified() => self.scroll_by((ROW + GAP) as f64, cx),
            "left" if !m.modified() && !self.wrap => self.scroll_side(self.left - self.cell * 8.),
            "right" if !m.modified() && !self.wrap => self.scroll_side(self.left + self.cell * 8.),
            "pageup" => self.scroll_by(-page, cx),
            "pagedown" => self.scroll_by(page, cx),
            "space" => self.scroll_by(if m.shift { -page } else { page }, cx),
            "home" => self.scroll_to(0., cx),
            "end" => self.scroll_to(f64::MAX, cx),
            "escape" if self.range().is_some() || self.marked.is_some() => (self.selected, self.marked) = (None, None),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn open_menu(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        let Some(at) = self.place_at(e.position, true) else { return };
        if !self.range().is_some_and(|(a, b)| at >= a && at < b) {
            self.selected = self.unit_at(e.position, 2);
        }
        let line = (at.line - self.lines.dropped) as usize;
        let text = self.lines.line(line).text.to_string();
        let mut items = vec![
            Item::action("Copy", Copy).enabled(self.range().is_some()),
            Item::new("Copy line").on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))),
            Item::action("Select all", SelectAll),
        ];
        if let Some(extra) = &self.extra {
            items.extend(extra(self, line, window, cx));
        }
        menu::open(At::Point(e.position), items, window, cx);
        cx.notify();
    }

    fn layout(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let ts = window.text_system();
        let id = ts.resolve_font(&font_of(&Look::default()));
        self.cell = ts.advance(id, px(SIZE), 'm').map(|s| f32::from(s.width)).unwrap_or(SIZE * 0.6);
        self.bounds = bounds;
        let cols = if self.wrap { (self.text_width() / self.cell) as usize } else { 0 };
        if cols != self.cols {
            self.cols = cols;
            self.measure(0);
        }
        // Held outside of the view, the mouse scrolls it while it selects.
        if let Some(Grip::Text(..)) = self.grip {
            let y = window.mouse_position().y;
            let over = f32::from(if y < bounds.top() { y - bounds.top() } else { (y - bounds.bottom()).max(px(0.)) });
            if over != 0. {
                self.scroll_by((over * 0.3) as f64, cx);
                self.dragged(window.mouse_position(), cx);
                window.request_animation_frame();
            }
        }
    }

    /// How the pieces of a line look, in order and without gaps.
    fn pieces(&self, line: &Line) -> Vec<(Range<usize>, Look)> {
        let base = Look {
            fg: Some(match line.about.level {
                Level::Error => 0xf4b3b5,
                Level::Warn => 0xf3dca8,
                Level::Debug => 0x9a9aa5,
                _ => 0xc8c8d0,
            }),
            ..Default::default()
        };
        let n = line.text.len();
        let mut out: Vec<(Range<usize>, Look)> = Vec::new();
        let mut put = |r: Range<usize>, look: Look| {
            let from = out.last().map_or(0, |p| p.0.end);
            if r.start > from {
                out.push((from..r.start, base));
            }
            if !r.is_empty() {
                out.push((r, look));
            }
        };
        if !line.spans.is_empty() {
            for s in line.spans {
                put(s.start as usize..s.end as usize, Look { fg: s.style.fg.or(base.fg), ..s.style });
            }
        } else if self.gutter == Gutter::Log && n <= COLOURED {
            for (r, kind) in json(line.text) {
                let fg = match kind {
                    Json::Key => 0x9a9aa5,
                    Json::Sign => 0x7c7c87,
                    Json::Value => 0x9fc3a0,
                    Json::Number => 0xc9a7e8,
                    Json::Message => if line.about.level == Level::Plain || line.about.level == Level::Info { 0xe6e6ea } else { base.fg.unwrap_or(0xe6e6ea) },
                };
                put(r, Look { fg: Some(fg), ..base });
            }
        }
        put(n..n, base);
        out
    }

    fn paint(&self, focused: bool, window: &mut Window, cx: &mut App) {
        let b = self.bounds;
        let (view, y0) = (self.view() as f32, self.scrolled());
        if self.count() == 0 {
            return;
        }
        let (mut i, off) = self.at_y(y0 + EDGE as f64);
        // The first line is above the edge by what's scrolled out of it. At the very top there's some room.
        let mut y = if y0 < EDGE as f64 && i == 0 { EDGE - y0 as f32 } else { -off };
        if i == 0 {
            y = EDGE - y0 as f32;
        }
        let text = Bounds::new(point(b.left() + px(self.text_left()), b.top()), size(px(self.text_width() + self.cell * 0.5), b.size.height));
        let range = self.range();
        while y < view && i < self.count() {
            let n = self.nth(i);
            let (line, id) = (self.lines.line(n), self.lines.dropped + n as u64);
            let mut starts = vec![0];
            if self.cols > 0 {
                lines::breaks(&line, self.cols, |at| starts.push(at));
            }
            let height = Self::height(starts.len(), 1) as f32;
            if self.marked == Some(id) {
                window.paint_quad(fill(Bounds::new(point(b.left(), b.top() + px(y - GAP / 2.)), size(b.size.width - px(BAR), px(height))), Hsla::from(theme::red()).opacity(0.13)));
            }
            self.paint_gutter(&line, n, y, height, window, cx);
            if accessibility_wanted() {
                window.note_access_text(Some(id), &self.words_of(&line), Bounds::new(point(b.left(), b.top() + px(y)), size(b.size.width - px(BAR), px(height))));
            }
            window.with_content_mask(Some(ContentMask { bounds: text }), |window| {
                let pieces = self.pieces(&line);
                for (row, start) in starts.iter().enumerate() {
                    let top = y + row as f32 * ROW;
                    let end = starts.get(row + 1).copied().unwrap_or(line.text.len());
                    if top + ROW < 0. || top > view {
                        continue;
                    }
                    let origin = point(text.left() - px(self.left), b.top() + px(top));
                    if let Some((from, to)) = range.filter(|(from, to)| id >= from.line && id <= to.line) {
                        let a = if id == from.line { from.byte } else { 0 };
                        let z = if id == to.line { to.byte } else { usize::MAX };
                        self.paint_behind(&line, *start..end, a..z, theme::selection().into(), id < to.line && end == line.text.len(), origin, window);
                    }
                    if !self.needle.is_empty() {
                        for r in hits(line.text, &self.needle, *start) {
                            if r.start >= end {
                                break;
                            }
                            self.paint_behind(&line, *start..end, r, Hsla::from(theme::accent()).opacity(0.38), false, origin, window);
                        }
                    }
                    self.paint_row(&line, *start..end, &pieces, origin, window, cx);
                }
            });
            y += height;
            i += 1;
        }
        self.paint_bars(focused, window);
    }

    fn cols_of(line: &Line, row: Range<usize>, r: Range<usize>) -> Range<usize> {
        let (from, to) = (r.start.clamp(row.start, row.end) - row.start, r.end.clamp(row.start, row.end) - row.start);
        if line.simple() {
            return from..to;
        }
        let mut at = 0..0;
        for (b, c) in lines::cells(&line.text[row]) {
            if b.end <= from {
                at.start = c.end;
            }
            if b.end <= to {
                at.end = c.end;
            }
        }
        at.start..at.end.max(at.start)
    }

    /// A colour behind some bytes of a row. `on`: a little further, because the selection goes on in the next line.
    #[allow(clippy::too_many_arguments)]
    fn paint_behind(&self, line: &Line, row: Range<usize>, bytes: Range<usize>, color: Hsla, on: bool, origin: Point<Pixels>, window: &mut Window) {
        let cols = Self::cols_of(line, row, bytes);
        let width = cols.len() as f32 * self.cell + if on { self.cell * 0.6 } else { 0. };
        if width > 0. {
            window.paint_quad(fill(Bounds::new(point(origin.x + px(cols.start as f32 * self.cell), origin.y), size(px(width), px(ROW))), color));
        }
    }

    fn shape(&self, text: &str, runs: &[TextRun], at: Point<Pixels>, window: &mut Window, cx: &mut App) {
        let line = window.text_system().shape_line(text.to_string().into(), px(SIZE), runs, None);
        let _ = line.paint(at, px(ROW), window, cx);
    }

    fn paint_row(&self, line: &Line, row: Range<usize>, pieces: &[(Range<usize>, Look)], origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
        // Only the columns in view, for a line of a megabyte that isn't wrapped.
        let first = (self.left / self.cell) as usize;
        let last = first + (self.text_width() / self.cell) as usize + 2;
        let runs = |r: &Range<usize>| -> Vec<TextRun> {
            let from = pieces.partition_point(|p| p.0.end <= r.start);
            let mut out = Vec::new();
            for (p, look) in pieces[from..].iter().take_while(|p| p.0.start < r.end) {
                let mut color = Hsla::from(rgb(look.fg.unwrap_or(0xc8c8d0)));
                if look.dim {
                    color.a = 0.7;
                }
                out.push(TextRun {
                    len: p.end.min(r.end) - p.start.max(r.start),
                    font: font_of(look),
                    color,
                    background_color: None,
                    underline: look.underline.then(|| UnderlineStyle { thickness: px(1.), color: Some(color), wavy: false }),
                    strikethrough: None,
                });
            }
            out
        };
        for (p, look) in pieces.iter().filter(|p| p.1.bg.is_some() && p.0.start < row.end && p.0.end > row.start) {
            self.paint_behind(line, row.clone(), p.clone(), rgb(look.bg.unwrap_or(0)).into(), false, origin, window);
        }
        if line.simple() {
            let r = (row.start + first).min(row.end)..(row.start + last).min(row.end);
            if !r.is_empty() {
                let x = px((r.start - row.start) as f32 * self.cell);
                self.shape(&line.text[r.clone()], &runs(&r), origin + point(x, px(0.)), window, cx);
            }
            return;
        }
        // Letters of the font stand in their columns by themselves. Others come from another font, with a width of
        // its own, so each begins at its column. Letters that join, as in Arabic, stay together.
        let kind = |g: &str| {
            let c = g.chars().next().unwrap_or(' ');
            if (c as u32) < 0x590 && c != '\t' { 0 } else if c.is_alphabetic() && (c as u32) < 0x1100 { 1 } else { 2 }
        };
        let text = &line.text[row.clone()];
        let mut open: Option<(Range<usize>, usize, u8)> = None;
        let flush = |open: &mut Option<(Range<usize>, usize, u8)>, window: &mut Window, cx: &mut App| {
            if let Some((r, col, _)) = open.take() {
                self.shape(&line.text[r.clone()], &runs(&r), origin + point(px(col as f32 * self.cell), px(0.)), window, cx);
            }
        };
        for (b, c) in lines::cells(text) {
            if c.end < first || c.start > last {
                continue;
            }
            let (k, bytes) = (kind(&text[b.clone()]), row.start + b.start..row.start + b.end);
            match open.as_mut() {
                Some((r, _, was)) if *was == k && k < 2 && r.end == bytes.start => r.end = bytes.end,
                _ => {
                    flush(&mut open, window, cx);
                    if &text[b] != "\t" {
                        open = Some((bytes, c.start, k));
                    }
                }
            }
        }
        flush(&mut open, window, cx);
    }

    /// A line as it's read out: where it's from and when, if that's shown, and all of its text.
    fn words_of(&self, line: &Line) -> String {
        let of_log = self.gutter == Gutter::Log;
        let time = (of_log && self.clock).then(|| crate::logs::local_time(line.about.nanos.into()));
        let name = self.names.get(line.about.source as usize).filter(|_| of_log).map(|n| n.0.to_string());
        time.into_iter().chain(name).chain([line.text.chars().take(READ).collect()]).collect::<Vec<_>>().join(" ")
    }

    fn paint_gutter(&self, line: &Line, n: usize, y: f32, height: f32, window: &mut Window, cx: &mut App) {
        let at = |x: f32| point(self.bounds.left() + px(x), self.bounds.top() + px(y));
        let run = |len: usize, color: Rgba, bold: bool| TextRun { len, font: font_of(&Look { bold, ..Default::default() }), color: color.into(), background_color: None, underline: None, strikethrough: None };
        match self.gutter {
            Gutter::None => {}
            Gutter::Numbers => {
                let text = (n + 1).to_string();
                let x = self.text_left() - 14. - text.len() as f32 * self.cell;
                self.shape(&text, &[run(text.len(), theme::faint(), false)], at(x), window, cx);
            }
            Gutter::Log => {
                let mut x = PAD;
                if line.about.stderr && line.about.level == Level::Plain {
                    window.paint_quad(fill(Bounds::new(at(3.), size(px(2.), px(height - GAP))), Hsla::from(theme::red()).opacity(0.5)));
                }
                if self.clock {
                    let text = crate::logs::local_time(line.about.nanos.into());
                    self.shape(&text, &[run(text.len(), theme::faint(), false)], at(x), window, cx);
                    x += CLOCK;
                }
                if let Some((name, color)) = self.names.get(line.about.source as usize) {
                    let text: String = name.chars().take(14).collect();
                    self.shape(&text, &[run(text.len(), rgb(*color), false)], at(x), window, cx);
                    x += self.names_width();
                }
                let tag = match line.about.level {
                    Level::Error => ("ERR", theme::red()),
                    Level::Warn => ("WARN", theme::amber()),
                    Level::Info => ("INFO", theme::blue()),
                    Level::Debug => ("DBG", theme::muted()),
                    Level::Plain => return,
                };
                if line.about.says {
                    let l = window.text_system().shape_line(tag.0.into(), px(9.5), &[run(tag.0.len(), tag.1, true)], None);
                    let _ = l.paint(at(x), px(ROW), window, cx);
                }
            }
        }
    }

    fn paint_bars(&self, focused: bool, window: &mut Window) {
        let b = self.bounds;
        let held = |g: bool| theme::white(if g { 0.34 } else if focused { 0.22 } else { 0.17 });
        if let Some((top, h)) = self.thumb() {
            // Where the errors are. When they're everywhere that says nothing.
            if self.gutter == Gutter::Log && self.keep != Keep::Errors && (1..=MARKS).contains(&self.lines.errors) {
                let n = self.count();
                for y in self.errors.iter().filter_map(|l| self.shown_at(*l)).map(|i| (i as f64 / n as f64 * (self.view() - 3.)) as f32) {
                    window.paint_quad(fill(Bounds::new(point(b.right() - px(BAR - 1.), b.top() + px(y)), size(px(BAR - 2.), px(2.))), Hsla::from(theme::red()).opacity(0.8)));
                }
            }
            window.paint_quad(fill(Bounds::new(point(b.right() - px(BAR - 2.), b.top() + px(top + 2.)), size(px(BAR - 4.), px(h - 4.))), held(matches!(self.grip, Some(Grip::Thumb(_))))).corner_radii(px(3.)));
        }
        if let Some((left, w)) = self.side_thumb() {
            window.paint_quad(fill(Bounds::new(point(b.left() + px(self.text_left() + left), b.bottom() - px(BAR - 2.)), size(px(w), px(BAR - 4.))), held(matches!(self.grip, Some(Grip::Side(_))))).corner_radii(px(3.)));
        }
    }
}

/// Where the filter's text is in a line, from a byte on.
fn hits(text: &str, needle: &str, from: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if needle.is_ascii() {
        let needle = needle.to_ascii_lowercase();
        // A match may begin in the row before.
        let mut at = from.saturating_sub(needle.len());
        while let Some(i) = lines::find(text.as_bytes(), needle.as_bytes(), at) {
            out.push(i..i + needle.len());
            at = i + needle.len();
            if out.len() > 200 {
                break;
            }
        }
        return out;
    }
    let (low, needle) = (text.to_lowercase(), needle.to_lowercase());
    // Bytes only line up when lower case is as long as upper case.
    if low.len() == text.len() {
        out.extend(low.match_indices(&needle).map(|(i, m)| i..i + m.len()).filter(|r| text.is_char_boundary(r.start) && text.is_char_boundary(r.end)));
    }
    out
}

/// The word around a byte: letters, digits and what holds names, paths and addresses together.
fn word_at(text: &str, at: usize) -> Range<usize> {
    let kind = |c: char| if c.is_alphanumeric() || "_-./@~%+".contains(c) { 0 } else if c.is_whitespace() { 1 } else { 2 };
    let Some(here) = text[at..].chars().next().or(text.chars().next_back()) else { return 0..0 };
    let at = if at == text.len() { at - here.len_utf8() } else { at };
    if kind(here) == 2 {
        return at..at + here.len_utf8();
    }
    let start = text[..at].char_indices().rev().take_while(|(_, c)| kind(*c) == kind(here)).last().map_or(at, |(i, _)| i);
    let end = at + text[at..].chars().take_while(|c| kind(*c) == kind(here)).map(char::len_utf8).sum::<usize>();
    // The full stop of a sentence isn't part of its last word.
    let end = if kind(here) == 0 && end - start > 1 && text[..end].ends_with('.') { end - 1 } else { end };
    start..end
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Json {
    Key,
    Sign,
    Value,
    Number,
    /// What the line is about.
    Message,
}

/// The parts of a line that is a JSON object. Nothing for any other line.
fn json(text: &str) -> Vec<(Range<usize>, Json)> {
    let b = text.as_bytes();
    let trimmed = text.trim();
    if !(trimmed.starts_with("{\"") && trimmed.ends_with('}')) {
        return Vec::new();
    }
    let (mut out, mut i, mut message) = (Vec::new(), 0, false);
    while i < b.len() {
        let start = i;
        match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
                let next = b[i..].iter().find(|c| !c.is_ascii_whitespace());
                if next == Some(&b':') {
                    out.push((start..i, Json::Key));
                    message = matches!(&text[start..i], "\"msg\"" | "\"message\"" | "\"error\"" | "\"err\"");
                } else {
                    out.push((start..i, if message { Json::Message } else { Json::Value }));
                    message = false;
                }
            }
            b'{' | b'}' | b'[' | b']' | b',' | b':' => {
                i += 1;
                if b[start] != b':' {
                    message = false;
                }
                out.push((start..i, Json::Sign));
            }
            c if c.is_ascii_whitespace() => i += 1,
            _ => {
                while i < b.len() && !matches!(b[i], b',' | b'}' | b']' | b' ' | b'"') {
                    i += 1;
                }
                i = i.max(start + 1);
                out.push((start..i, Json::Number));
                message = false;
            }
        }
    }
    // Whatever was in there, no piece ends inside a character.
    out.retain(|(r, _)| text.is_char_boundary(r.start) && text.is_char_boundary(r.end));
    out
}

impl Render for Pane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, that) = (cx.entity(), cx.entity());
        div()
            .id("pane")
            // Its value is what's in view, from the lines that are painted.
            .access(|a| a.role(AccessRole::TextArea).label(match self.gutter { Gutter::Log => "Log", Gutter::Numbers => "File", Gutter::None => "Text" }).menu())
            .key_context("Pane")
            .track_focus(&self.focus)
            .size_full()
            .border_1()
            .border_color(theme::white(0.))
            .focus_visible(|s| s.border_color(theme::accent()))
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::select_all))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::open_menu))
            .on_scroll_wheel(cx.listener(Self::wheel))
            .child(
                canvas(
                    move |bounds, window, cx| this.update(cx, |t, cx| t.layout(bounds, window, cx)),
                    move |bounds, _, window, cx| {
                        let (focused, held) = {
                            let t = that.read(cx);
                            (t.focus.is_focused(window), t.grip.is_some())
                        };
                        window.with_content_mask(Some(ContentMask { bounds }), |window| {
                            // Drawing reads the lines and needs the app too, so they're out of it meanwhile.
                            that.update(cx, |t, cx| t.paint(focused, window, cx));
                        });
                        if held {
                            window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                                if phase.bubble() {
                                    that.update(cx, |t, cx| match e.pressed_button {
                                        Some(MouseButton::Left) => t.dragged(e.position, cx),
                                        _ => t.grip = None,
                                    });
                                }
                            });
                        }
                    },
                )
                .size_full(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `use gpui::*` brings gpui's own `test` macro into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn json_is_taken_apart() {
        let kinds = |s: &str| json(s).into_iter().filter(|(_, k)| *k != Json::Sign).map(|(r, k)| (s[r].to_string(), k)).collect::<Vec<_>>();
        assert_eq!(
            kinds(r#"{"level":"info","job":154,"msg":"do\"ne","ok":true,"in":{"a":[1,"x"]}}"#),
            [("\"level\"", Json::Key), ("\"info\"", Json::Value), ("\"job\"", Json::Key), ("154", Json::Number), ("\"msg\"", Json::Key), ("\"do\\\"ne\"", Json::Message), ("\"ok\"", Json::Key), ("true", Json::Number), ("\"in\"", Json::Key), ("\"a\"", Json::Key), ("1", Json::Number), ("\"x\"", Json::Value)].map(|(s, k)| (s.to_string(), k))
        );
        assert!(json("plain {\"a\":1}").is_empty());
        // Cut off or odd, but never out of bounds or inside a character.
        for s in ["{\"a\\", "{\"é\\é}", "{\"a\":é}", "{\"", "{\"a\":\"\\\"}"] {
            json(s);
        }
    }

    #[::core::prelude::v1::test]
    fn words_hold_paths_together() {
        let at = |s: &str, i| s[word_at(s, i)].to_string();
        assert_eq!(at("open /var/log/x.txt: no", 8), "/var/log/x.txt");
        assert_eq!(at("The end.", 5), "end");
        assert_eq!(at("a  b", 1), "  ");
        assert_eq!((at("", 0), at("ab", 2)), (String::new(), "ab".into()));
    }

    fn filled(n: usize, cx: &mut TestAppContext) -> Entity<Pane> {
        let mut l = Lines::default();
        for i in 0..n {
            let about = About { level: if i % 1000 == 500 { Level::Error } else { Level::Plain }, says: true, ..Default::default() };
            l.push(&if i % 3 == 0 { "word ".repeat(60) } else { format!("line {i}") }, &[], about);
        }
        cx.new(|cx| {
            let mut p = Pane::new(Gutter::Log, cx);
            p.bounds = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(400.)));
            p.show(l, true, cx);
            p.cols = 80;
            p.measure(0);
            p
        })
    }

    #[::core::prelude::v1::test]
    fn heights_and_lines_agree() {
        let mut app = TestAppContext::single();
        let pane = filled(3000, &mut app);
        pane.update(&mut app, |p, cx| {
            for i in [0, 1, 511, 512, 513, 1500, 2999] {
                assert_eq!(p.at_y(p.y_of(i)), (i, 0.));
                assert_eq!(p.at_y(p.y_of(i) + 5.).0, i);
            }
            assert_eq!((p.is_following(), p.scrolled()), (true, p.furthest()));
            p.scroll_by(-1000., cx);
            assert!(!p.is_following() && (p.scrolled() - (p.furthest() - 1000.)).abs() < 0.01);
            // More lines don't move what's in view, and neither does dropping old ones.
            let before = p.at_y(p.scrolled() + EDGE as f64);
            let seen = p.lines.line(before.0).text.to_string();
            let mut more = Lines::default();
            (0..600).for_each(|_| more.push("more", &[], About::default()));
            p.append(&more, 1000, usize::MAX, cx);
            assert_eq!((p.unseen, p.lines.len(), p.lines.dropped), (600, 1040, 2560));
            let after = p.at_y(p.scrolled() + EDGE as f64);
            assert_eq!((p.lines.line(after.0).text, after.0 as u64 + 2560), (seen.as_str(), before.0 as u64));
            p.scroll_to(f64::MAX, cx);
            assert!(p.is_following() && p.unseen == 0);
        });
    }

    #[::core::prelude::v1::test]
    fn jumping_from_error_to_error() {
        let mut app = TestAppContext::single();
        let pane = filled(3000, &mut app);
        pane.update(&mut app, |p, cx| {
            let mut go = |p: &mut Pane, back| {
                assert!(p.jump(back, cx));
                p.marked.unwrap()
            };
            assert_eq!([go(p, true), go(p, true), go(p, true), go(p, true)], [2500, 1500, 500, 2500], "round to the last one");
            assert_eq!([go(p, false), go(p, false)], [500, 1500]);
            assert!(!p.is_following(), "what's looked at stays in view");
        });
    }

    #[::core::prelude::v1::test]
    fn what_is_selected_is_what_was_written() {
        let mut app = TestAppContext::single();
        let pane = filled(10, &mut app);
        pane.update(&mut app, |p, cx| {
            p.selected = Some((Place { line: 4, byte: 4 }, Place { line: 1, byte: 5 }));
            assert_eq!(p.selection().unwrap(), format!("1\nline 2\n{}\nline", "word ".repeat(60)));
            p.filter("LINE", Keep::All, cx);
            assert_eq!(p.selection().unwrap(), "1\nline 2\nline", "only what the filter shows");
            assert_eq!((p.count(), p.all_text().lines().count()), (6, 6));
            p.filter("", Keep::Errors, cx);
            assert_eq!(p.count(), 0);
        });
    }
}
