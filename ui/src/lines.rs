//! Lines of text, kept small: a container's log, a file, an error message. What a line needs to be drawn is
//! worked out once, when it comes in. Lines are kept in blocks, so the oldest can go without moving the rest.
use std::collections::VecDeque;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub const BLOCK: usize = 512;
/// A line says what it is near its beginning, if it does at all.
const HEAD: usize = 200;
const TAB: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    #[default]
    Plain,
}

/// How a program coloured a piece of its text.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct Style {
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
}

/// A coloured piece of a line, in bytes of the line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub style: Style,
}

/// What comes with a line besides its text.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct About {
    /// Nanoseconds since 1970, or 0.
    pub nanos: i64,
    /// Which of several containers wrote it.
    pub source: u8,
    pub stderr: bool,
    pub level: Level,
    /// The line itself says its level, rather than going on from the one before, as in a stack trace.
    pub says: bool,
}

#[derive(Clone, Copy)]
struct Entry {
    start: u32,
    len: u32,
    cols: u32,
    spans: u32,
    span_count: u32,
    about: About,
}

#[derive(Default)]
struct Block {
    /// The lines one after the other, each with a newline.
    text: String,
    lines: Vec<Entry>,
    spans: Vec<Span>,
}

#[derive(Clone, Copy)]
pub struct Line<'a> {
    pub text: &'a str,
    /// Its width in letters of the fixed-width font.
    pub cols: usize,
    pub spans: &'a [Span],
    pub about: About,
}

impl Line<'_> {
    /// Every byte is one letter wide, as in nearly every line of a log.
    pub fn simple(&self) -> bool {
        self.cols == self.text.len() && self.text.is_ascii()
    }
}

#[derive(Default)]
pub struct Lines {
    blocks: VecDeque<Block>,
    len: usize,
    bytes: usize,
    /// How many lines have been dropped since the beginning: a line's place plus this never changes.
    pub dropped: u64,
    pub errors: usize,
    /// The widest line so far.
    pub widest: usize,
}

impl Lines {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn line(&self, i: usize) -> Line<'_> {
        let b = &self.blocks[i / BLOCK];
        let e = &b.lines[i % BLOCK];
        Line { text: &b.text[e.start as usize..(e.start + e.len) as usize], cols: e.cols as usize, spans: &b.spans[e.spans as usize..(e.spans + e.span_count) as usize], about: e.about }
    }

    pub fn push(&mut self, text: &str, spans: &[Span], about: About) {
        if self.len % BLOCK == 0 {
            self.blocks.push_back(Block::default());
        }
        let b = self.blocks.back_mut().expect("there is one");
        let cols = columns(text);
        b.lines.push(Entry { start: b.text.len() as u32, len: text.len() as u32, cols: cols as u32, spans: b.spans.len() as u32, span_count: spans.len() as u32, about });
        b.text.push_str(text);
        b.text.push('\n');
        b.spans.extend_from_slice(spans);
        self.len += 1;
        self.bytes += text.len() + 1;
        self.errors += (about.level == Level::Error && about.says) as usize;
        self.widest = self.widest.max(cols);
    }

    pub fn append(&mut self, from: &Lines) {
        for i in 0..from.len() {
            let l = from.line(i);
            self.push(l.text, l.spans, l.about);
        }
    }

    /// Plain text, as from a file.
    pub fn from_text(text: &str) -> Lines {
        let (mut out, mut ansi, mut line, mut spans) = (Lines::default(), Ansi::default(), String::new(), Vec::new());
        for raw in text.lines() {
            line.clear();
            spans.clear();
            ansi.read(raw, &mut line, &mut spans);
            out.push(&line, &spans, About::default());
        }
        out
    }

    /// Drops the oldest blocks while there are more lines or bytes than this. Returns how many lines went.
    pub fn trim(&mut self, lines: usize, bytes: usize) -> usize {
        let before = self.len;
        while self.blocks.len() > 1 && (self.len - self.blocks[0].lines.len() >= lines || self.bytes > bytes) {
            let b = self.blocks.pop_front().expect("more than one");
            self.len -= b.lines.len();
            self.bytes -= b.text.len();
            self.errors -= b.lines.iter().filter(|e| e.about.level == Level::Error && e.about.says).count();
            self.dropped += b.lines.len() as u64;
        }
        before - self.len
    }

    /// The lines from `from` on that `keep` and that have `needle` in them, in any case.
    pub fn matching(&self, from: usize, needle: &str, keep: impl Fn(&About) -> bool) -> Vec<u32> {
        let mut out = Vec::new();
        let needle = needle.to_lowercase();
        for (n, b) in self.blocks.iter().enumerate().skip(from / BLOCK) {
            let first = if n == from / BLOCK { from % BLOCK } else { 0 };
            if needle.is_empty() {
                out.extend((first..b.lines.len()).filter(|i| keep(&b.lines[*i].about)).map(|i| (n * BLOCK + i) as u32));
                continue;
            }
            if !needle.is_ascii() {
                let line = |e: &Entry| b.text[e.start as usize..(e.start + e.len) as usize].to_lowercase();
                out.extend((first..b.lines.len()).filter(|i| keep(&b.lines[*i].about) && line(&b.lines[*i]).contains(&needle)).map(|i| (n * BLOCK + i) as u32));
                continue;
            }
            // Through the whole block at once, which is much faster than line by line. No match can cross a newline.
            let (text, mut i) = (b.text.as_bytes(), first);
            while i < b.lines.len() {
                let Some(at) = find(text, needle.as_bytes(), b.lines[i].start as usize) else { break };
                i = b.lines.partition_point(|e| e.start as usize <= at) - 1;
                if keep(&b.lines[i].about) {
                    out.push((n * BLOCK + i) as u32);
                }
                i += 1;
            }
        }
        out
    }
}

/// Where `needle`, in lower case, is found from `at` on, in any case.
pub fn find(text: &[u8], needle: &[u8], at: usize) -> Option<usize> {
    let (low, up) = (*needle.first()?, needle[0].to_ascii_uppercase());
    let last = text.len().checked_sub(needle.len())?;
    let mut i = at;
    while i <= last {
        i += text[i..=last].iter().position(|b| *b == low || *b == up)?;
        if text[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The characters of a text as people see them, each with the bytes and the columns it takes.
pub fn cells(text: &str) -> impl Iterator<Item = (Range<usize>, Range<usize>)> + '_ {
    let mut col = 0;
    text.grapheme_indices(true).map(move |(i, g)| {
        let from = col;
        col = if g == "\t" { (col / TAB + 1) * TAB } else { col + g.width() };
        (i..i + g.len(), from..col)
    })
}

fn columns(text: &str) -> usize {
    if text.is_ascii() && !text.contains('\t') { text.len() } else { cells(text).last().map_or(0, |c| c.1.end) }
}

/// Where the rows of a line begin, after the first one, when it's wrapped at `width` columns: behind a space if
/// there is one near the end of the row.
pub fn breaks(line: &Line, width: usize, mut at: impl FnMut(usize)) {
    let slack = (width / 3).min(24);
    if line.cols <= width {
        return;
    }
    if line.simple() {
        let (b, mut from) = (line.text.as_bytes(), 0);
        while b.len() - from > width {
            let hard = from + width;
            from = (hard - slack..=hard).rev().find(|i| b[i - 1] == b' ').unwrap_or(hard);
            at(from);
        }
        return;
    }
    let (mut start, mut space) = (0, None);
    for (bytes, cols) in cells(line.text) {
        if cols.end - start > width && cols.start > start {
            let (byte, col) = space.filter(|(_, c)| c + slack >= start + width).unwrap_or((bytes.start, cols.start));
            at(byte);
            (start, space) = (col, None);
        }
        if &line.text[bytes.clone()] == " " {
            space = Some((bytes.end, cols.end));
        }
    }
}

pub fn rows(line: &Line, width: usize) -> usize {
    let mut n = 1;
    breaks(line, width, |_| n += 1);
    n
}

// The terminal's sixteen colours. Its black would be invisible here, so it's a grey.
fn palette(i: u16) -> u32 {
    if i == 0 { 0x7c7c87 } else { crate::terminal::indexed(i as u8) }
}

/// Turns what programs write for a terminal into text and colours. A colour goes on into the next line, as in
/// a terminal, until it's switched off.
#[derive(Default, Clone)]
pub struct Ansi {
    style: Style,
    /// Text and background have changed places.
    inverse: bool,
}

fn is_text(b: u8) -> bool {
    b >= 0x20 && b != 0x7f || b == b'\t'
}

impl Ansi {
    /// Adds a raw line to an empty `text`, and its coloured pieces to `spans`.
    pub fn read(&mut self, raw: &str, text: &mut String, spans: &mut Vec<Span>) {
        let b = raw.as_bytes();
        if self.style == Style::default() && !self.inverse && b.iter().all(|b| is_text(*b)) {
            return text.push_str(raw);
        }
        let (mut i, mut from, mut over) = (0, 0, false);
        while i < b.len() {
            if is_text(b[i]) {
                let end = b[i..].iter().position(|b| !is_text(*b)).map_or(b.len(), |n| i + n);
                if std::mem::take(&mut over) {
                    text.clear();
                    spans.clear();
                    from = 0;
                }
                text.push_str(&raw[i..end]);
                i = end;
                continue;
            }
            match b[i] {
                // Back to the beginning of the line: what comes next is written over it, as progress bars do.
                b'\r' => over = true,
                8 => {
                    text.pop();
                    from = from.min(text.len());
                }
                0x1b => {
                    self.close(from, text, spans);
                    i = self.escape(b, i);
                    from = text.len();
                    while !raw.is_char_boundary(i) {
                        i += 1;
                    }
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
        self.close(from, text, spans);
    }

    fn close(&self, from: usize, text: &str, spans: &mut Vec<Span>) {
        let mut style = self.style;
        if from == text.len() || style == Style::default() && !self.inverse {
            return;
        }
        if self.inverse {
            (style.fg, style.bg) = (Some(style.bg.unwrap_or(0x16161a)), Some(style.fg.unwrap_or(0xc8c8d0)));
        }
        spans.push(Span { start: from as u32, end: text.len() as u32, style });
    }

    /// One escape sequence. Returns where it ends.
    fn escape(&mut self, b: &[u8], at: usize) -> usize {
        match b.get(at + 1) {
            Some(b'[') => {
                let Some(end) = (at + 2..b.len()).find(|i| (0x40..=0x7e).contains(&b[*i])) else { return b.len() };
                if b[end] == b'm' {
                    self.colours(std::str::from_utf8(&b[at + 2..end]).unwrap_or(""));
                }
                end + 1
            }
            // A title or a link, up to a bell or another escape.
            Some(b']' | b'P' | b'_' | b'^') => match (at + 2..b.len()).find(|i| b[*i] == 7 || b[*i] == 0x1b) {
                Some(end) if b[end] == 7 => end + 1,
                Some(end) if b.get(end + 1) == Some(&b'\\') => end + 2,
                Some(end) => end,
                None => b.len(),
            },
            Some(b' '..=b'/') => (at + 3).min(b.len()),
            Some(0..=0x7f) => at + 2,
            _ => at + 1,
        }
    }

    fn colours(&mut self, codes: &str) {
        if codes.contains([':', '<', '>', '?']) {
            return;
        }
        let mut n = codes.split(';').map(|c| c.parse::<u16>().unwrap_or(0));
        let more = |n: &mut dyn Iterator<Item = u16>| match n.next()? {
            5 => Some(crate::terminal::indexed(n.next()? as u8)),
            2 => Some((n.next()? as u32 & 255) << 16 | (n.next()? as u32 & 255) << 8 | n.next()? as u32 & 255),
            _ => None,
        };
        let s = &mut self.style;
        while let Some(code) = n.next() {
            match code {
                0 => (*s, self.inverse) = (Style::default(), false),
                1 => s.bold = true,
                2 => s.dim = true,
                3 => s.italic = true,
                4 => s.underline = true,
                7 => self.inverse = true,
                22 => (s.bold, s.dim) = (false, false),
                23 => s.italic = false,
                24 => s.underline = false,
                27 => self.inverse = false,
                30..=37 => s.fg = Some(palette(code - 30)),
                38 => s.fg = more(&mut n),
                39 => s.fg = None,
                40..=47 => s.bg = Some(palette(code - 40)),
                48 => s.bg = more(&mut n),
                49 => s.bg = None,
                90..=97 => s.fg = Some(palette(code - 90 + 8)),
                100..=107 => s.bg = Some(palette(code - 100 + 8)),
                _ => {}
            }
        }
    }
}

fn named(word: &[u8]) -> Option<Level> {
    let is = |names: &[&str]| names.iter().any(|n| n.as_bytes().eq_ignore_ascii_case(word));
    if is(&["error", "err", "fatal", "panic", "crit", "critical", "emerg", "alert", "severe"]) {
        Some(Level::Error)
    } else if is(&["warn", "warning", "wrn"]) {
        Some(Level::Warn)
    } else if is(&["info", "inf", "notice"]) {
        Some(Level::Info)
    } else if is(&["debug", "dbg", "trace", "trc", "verbose"]) {
        Some(Level::Debug)
    } else {
        None
    }
}

/// The level a line declares, in the common shapes: `level=warn`, `"level":"error"`, `"level":50` (pino),
/// `[ERROR]`, `ERROR:`, ` WARN `, `E1118 13:33` (glog), and `ValueError: …`. None when it declares nothing.
pub fn level(text: &str) -> Option<Level> {
    let b = &text.as_bytes()[..text.len().min(HEAD)];
    if b.len() > 5 && b[5] == b' ' && b[1..5].iter().all(u8::is_ascii_digit) {
        match b[0] {
            b'E' | b'F' => return Some(Level::Error),
            b'W' => return Some(Level::Warn),
            b'I' => return Some(Level::Info),
            _ => {}
        }
    }
    let (mut found, mut i, mut before) = (None, 0, &b[..0]);
    while i < b.len() {
        if !b[i].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let (word, last) = (&b[start..i], std::mem::replace(&mut before, &b[start..i]));
        // The value of a "level" of its own decides, whatever else the line says.
        let between = &b[start - (start - (last.as_ptr() as usize + last.len()).saturating_sub(b.as_ptr() as usize)).min(start)..start];
        let key = ["level", "lvl", "severity", "loglevel"].iter().any(|k| k.as_bytes().eq_ignore_ascii_case(last));
        if key && !between.is_empty() && between.len() <= 4 && between.iter().all(|c| b"=:\" ".contains(c)) && between.iter().any(|c| b"=:".contains(c)) {
            let number = std::str::from_utf8(word).ok().and_then(|w| w.parse::<u32>().ok());
            let by_number = number.map(|n| if n >= 50 { Level::Error } else if n >= 40 { Level::Warn } else if n >= 30 { Level::Info } else { Level::Debug });
            if let Some(l) = named(word).or(by_number) {
                return Some(l);
            }
        }
        if found.is_some() {
            continue;
        }
        let (prev, next) = (start.checked_sub(1).map(|p| b[p]), b.get(i).copied());
        let begins = matches!(prev, None | Some(b' ' | b'\t' | b'[' | b'|' | b'(' | b'<' | b'"'));
        match named(word) {
            Some(l) if begins => {
                let loud = !word.iter().any(u8::is_ascii_lowercase);
                let tagged = matches!(next, Some(b':' | b']' | b'|' | b')' | b'>')) || next == Some(b'!') && loud;
                let alone = matches!(next, None | Some(b' ' | b'\t'));
                // "no error", "0 errors", "for more info": plain words only count for errors, and not when they're denied.
                let denied = ["no", "without", "any", "if", "0", "zero"].iter().any(|w| w.as_bytes().eq_ignore_ascii_case(last));
                if tagged || alone && (loud || prev.is_none() || prev == Some(b'[') || l == Level::Error && !denied) {
                    found = Some(l);
                }
            }
            None if next == Some(b':') && (word.ends_with(b"Error") || word.ends_with(b"Exception")) => found = Some(Level::Error),
            None if word == b"Traceback" && start == 0 || word == b"panicked" => found = Some(Level::Error),
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(raw: &str) -> (String, Vec<(String, Style)>) {
        let (mut a, mut text, mut spans) = (Ansi::default(), String::new(), Vec::new());
        a.read(raw, &mut text, &mut spans);
        let pieces = spans.iter().map(|s| (text[s.start as usize..s.end as usize].to_string(), s.style)).collect();
        (text, pieces)
    }

    #[test]
    fn colours_become_spans() {
        let (text, s) = read("\x1b[31mred\x1b[0m plain \x1b[1;32mbold green\x1b[0m");
        assert_eq!(text, "red plain bold green");
        assert_eq!(s.iter().map(|x| (x.0.as_str(), x.1.fg, x.1.bold)).collect::<Vec<_>>(), [("red", Some(0xf2777a), false), ("bold green", Some(0x8fd18a), true)]);
        let (text, s) = read("\x1b[38;2;1;2;3ma\x1b[38;5;196mb\x1b[39mc");
        assert_eq!((text.as_str(), s[0].1.fg, s[1].1.fg, s.len()), ("abc", Some(0x010203), Some(0xff0000), 2));
        // A link, a title, a screen command and a cut-off sequence leave only what one would see.
        assert_eq!(read("\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\ \x1b]0;title\x07a\x1b[2Kb\x1b(Bc\x1b[1").0, "link abc");
        assert_eq!(read("\x1bé\x1b[é").0, "é", "never into the middle of a character");
    }

    #[test]
    fn a_colour_goes_on_into_the_next_line() {
        let (mut a, mut spans) = (Ansi::default(), Vec::new());
        a.read("\x1b[33mone", &mut String::new(), &mut spans);
        a.read("two\x1b[m three", &mut String::new(), &mut spans);
        assert_eq!(spans.iter().map(|s| (s.start, s.end)).collect::<Vec<_>>(), [(0, 3), (0, 3)]);
    }

    #[test]
    fn what_is_written_over_is_gone() {
        assert_eq!(read("10%\r50%\r100%").0, "100%");
        assert_eq!(read("done\r").0, "done");
        assert_eq!(read("ab\x08c\x07").0, "ac");
    }

    #[test]
    fn levels() {
        for (l, want) in [
            ("time=\"x\" level=warning msg=\"[http] listening\"", Some(Level::Warn)),
            ("{\"level\":\"error\",\"msg\":\"boom\"}", Some(Level::Error)),
            ("{\"time\":1,\"level\":50,\"msg\":\"boom\"}", Some(Level::Error)),
            ("{\"level\": \"info\", \"msg\": \"no error: fine\"}", Some(Level::Info)),
            ("{\"severity\":\"WARNING\"}", Some(Level::Warn)),
            ("2026/11/18 13:34:01 INFO api listening addr=:8080", Some(Level::Info)),
            ("2026-11-18T13:34:01Z\tERROR\tmain.go:3\tno", Some(Level::Error)),
            ("[DEBUG] cache hit", Some(Level::Debug)),
            ("2026/12/27 10:02:13 [notice] 1#1: nginx/1.31", Some(Level::Info)),
            ("panic: runtime error: index out of range", Some(Level::Error)),
            ("LOG:  database system is ready to accept connections", None),
            ("ERROR:  relation \"x\" does not exist", Some(Level::Error)),
            ("WARN slow job 154", Some(Level::Warn)),
            ("npm ERR! code ELIFECYCLE", Some(Level::Error)),
            ("E1118 13:33:50.123456 1 main.go:1] no", Some(Level::Error)),
            ("ValueError: bad", Some(Level::Error)),
            ("java.lang.NullPointerException: x", Some(Level::Error)),
            ("thread 'main' panicked at src/main.rs:2:5:", Some(Level::Error)),
            ("an error occurred", Some(Level::Error)),
            ("finished with 0 errors, no error found", None),
            ("see the docs for more info on this", None),
            ("cannot reach db", None),
            ("GET /error HTTP/1.1", None),
            ("", None),
        ] {
            assert_eq!(level(l), want, "{l}");
        }
    }

    #[test]
    fn wrapping_goes_by_columns_and_prefers_spaces() {
        let at = |text: &str, width| {
            let l = Line { text, cols: columns(text), spans: &[], about: About::default() };
            let mut out = Vec::new();
            breaks(&l, width, |i| out.push(i));
            assert_eq!(rows(&l, width), out.len() + 1);
            out
        };
        assert_eq!(at("0123456789", 10), Vec::<usize>::new());
        assert_eq!(at("0123456789a", 10), [10]);
        assert_eq!(at("0123456 89abc", 10), [8]);
        assert_eq!(at("0 23456789abc", 10), [10], "too far back");
        assert_eq!(at("日本語日本語", 5), [6, 12], "two columns each, and never half a character");
        assert_eq!(at("é234567 90123", 10), [9]);
        assert_eq!((columns("a\tb"), columns("👍🏽")), (9, 2));
    }

    #[test]
    fn finding_lines() {
        let mut l = Lines::default();
        for i in 0..1200 {
            let about = About { level: if i % 100 == 0 { Level::Error } else { Level::Plain }, says: true, ..Default::default() };
            l.push(&format!("Line {i} of the Log é"), &[], about);
        }
        assert_eq!((l.len(), l.errors, l.line(700).text), (1200, 12, "Line 700 of the Log é"));
        assert_eq!(l.matching(0, "LINE 11", |_| true).len(), 111, "11, 110 to 119 and 1100 to 1199");
        assert_eq!(l.matching(1100, "line 11", |_| true).len(), 100);
        assert_eq!(l.matching(0, "log É", |_| true).len(), 1200);
        assert_eq!(l.matching(0, "", |a| a.level == Level::Error).len(), 12);
        assert_eq!(l.matching(0, "é\nline", |_| true).len() + l.matching(0, "log é line", |_| true).len(), 0);
        assert_eq!(l.trim(600, usize::MAX), 512);
        assert_eq!((l.len(), l.dropped, l.errors, l.line(0).text), (688, 512, 6, "Line 512 of the Log é"));
        assert_eq!(l.trim(600, 100), 512, "always keeps the last block");
    }

    #[test]
    fn text_of_a_file() {
        let l = Lines::from_text("a\r\n\n\tb");
        assert_eq!((0..l.len()).map(|i| l.line(i).text).collect::<Vec<_>>(), ["a", "", "\tb"]);
        assert_eq!((l.line(2).cols, l.widest), (9, 9));
    }
}
