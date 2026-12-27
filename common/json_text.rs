// Reads JSON that a person has written, and says in plain words where it's wrong. The daemon and the app share it.
#![allow(dead_code)]
use serde_json::{Map, Value};

#[derive(Debug, PartialEq, Clone)]
pub struct Mistake {
    /// From 1, as editors count.
    pub line: usize,
    pub column: usize,
    pub says: String,
}

impl std::fmt::Display for Mistake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Line {}: {}", self.line, self.says)
    }
}

/// The object in the text. JSON allows other things on their own, a settings file doesn't.
pub fn object(text: &str) -> Result<Map<String, Value>, Mistake> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(o)) => match twice(text) {
            Some(m) => Err(m),
            None => Ok(o),
        },
        Ok(_) => Err(Mistake { line: 1, column: 1, says: "This has to start with { and end with }.".into() }),
        Err(e) => Err(explain(text, &e)),
    }
}

fn explain(text: &str, e: &serde_json::Error) -> Mistake {
    let what = e.to_string();
    let what = what.split(" at line ").next().unwrap_or_default();
    let (mut line, mut column) = (e.line().max(1), e.column().max(1));
    // It's found where the text goes on, but people look for a missing comma where one belongs.
    let before = |line: usize, column: usize| -> &str {
        let start: usize = text.split_inclusive('\n').take(line - 1).map(str::len).sum();
        let mut end = (start + column - 1).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text[..end].trim_end()
    };
    let mut back = || {
        let t = before(line, column);
        line = t.matches('\n').count() + 1;
        column = t.rsplit('\n').next().unwrap_or_default().chars().count() + 1;
    };
    if what.starts_with("EOF") {
        back();
    }
    let says = match what {
        "trailing comma" => {
            back();
            column -= 1;
            "There's a comma after the last entry. Take it out."
        }
        "expected `,` or `}`" | "expected `,` or `]`" => {
            back();
            "Something is missing after this, probably a comma."
        }
        "expected `:`" => "A colon belongs between a name and its value.",
        "key must be a string" => "A name has to be in \"double quotes\".",
        "expected value" => "This isn't a value. Text has to be in \"double quotes\", and there are no comments in JSON.",
        "expected ident" => "This isn't a value. Did you mean true, false or null?",
        "trailing characters" => "There's something after the last }.",
        "invalid escape" => "A \\ in a text has to be written twice: \\\\.",
        "invalid number" | "number out of range" => "This isn't a number JSON knows.",
        w if w.starts_with("control character") => {
            back();
            "This text has no closing quote."
        }
        w if w.starts_with("EOF while parsing a string") => "A text has no closing quote.",
        w if w.starts_with("EOF while parsing a list") => "A list isn't closed. There's a ] missing.",
        w if w.starts_with("EOF") => "The end is missing. There's a } too few.",
        w => return Mistake { line, column, says: format!("This isn't JSON: {w}.") },
    };
    Mistake { line, column, says: says.into() }
}

/// An outermost entry that's there twice, of which only the last would count.
fn twice(text: &str) -> Option<Mistake> {
    let (mut depth, mut line, mut seen, mut i, b) = (0, 1, Vec::new(), 0, text.as_bytes());
    while i < b.len() {
        match b[i] {
            b'\n' => line += 1,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth -= 1,
            b'"' => {
                let start = i;
                i += 1;
                while b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                if depth == 1 && text[i + 1..].trim_start().starts_with(':') {
                    let key = &text[start..=i];
                    if seen.contains(&key) {
                        let column = text[..start].rsplit('\n').next().unwrap_or_default().chars().count() + 1;
                        return Some(Mistake { line, column, says: format!("{key} is there twice. Take one out.") });
                    }
                    seen.push(key);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrong(text: &str) -> (usize, usize, String) {
        let m = object(text).unwrap_err();
        (m.line, m.column, m.says)
    }

    #[test]
    fn it_says_where_and_what() {
        for (text, line, column, word) in [
            ("{\n  \"a\": 1\n  \"b\": 2\n}", 2, 9, "comma"),
            ("{\n  \"a\": 1,\n}", 2, 9, "comma after the last"),
            ("{\n  \"a\": [1, 2\n}", 2, 13, "missing"),
            ("{\n  a: 1\n}", 2, 3, "double quotes"),
            ("{\n  \"a\" 1\n}", 2, 7, "colon"),
            ("{\n  \"a\": yes\n}", 2, 8, "double quotes"),
            ("{\n  // why\n  \"a\": 1\n}", 2, 3, "double quotes"),
            ("{\n  \"a\": \"x\n}", 2, 10, "closing quote"),
            ("{\n  \"a\": 1\n", 2, 9, "}"),
            ("{}\n}", 2, 1, "after the last"),
            ("[1]", 1, 1, "start with {"),
            ("", 1, 1, "}"),
            ("{\"é\": 1 \"b\": 2}", 1, 8, "comma"),
            ("{\"a\": 1,\n \"b\": {\"a\": 2},\n \"a\": 3}", 3, 2, "twice"),
        ] {
            let (l, c, says) = wrong(text);
            assert!((l, c) == (line, column) && says.contains(word), "{text:?}: {l}:{c} {says}");
        }
        assert_eq!(object("{\"a\": {\"b\": 1}, \"b\": [\"a\", \"a\"]}").unwrap().len(), 2);
    }
}
