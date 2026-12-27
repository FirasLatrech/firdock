//! Keystroke → bytes for the PTY (xterm conventions).

use gpui::Keystroke;

pub fn to_bytes(ks: &Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    let m = &ks.modifiers;
    let code = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.control as u8;
    let s = |x: &str| Some(x.as_bytes().to_vec());
    let csi_mod = |fin: char| {
        if code > 1 {
            Some(format!("\x1b[1;{code}{fin}").into_bytes())
        } else if app_cursor {
            Some(format!("\x1bO{fin}").into_bytes())
        } else {
            Some(format!("\x1b[{fin}").into_bytes())
        }
    };
    let tilde = |n: u8| Some(if code > 1 { format!("\x1b[{n};{code}~") } else { format!("\x1b[{n}~") }.into_bytes());

    match ks.key.as_str() {
        // Shift/Option+Enter = newline inside Claude/Codex prompts.
        "enter" => return if m.shift || m.alt { s("\x1b\r") } else { s("\r") },
        "tab" => return if m.shift { s("\x1b[Z") } else { s("\t") },
        "escape" => return s("\x1b"),
        "backspace" => return if m.control { s("\x08") } else if m.alt { s("\x1b\x7f") } else { s("\x7f") },
        "space" if m.control => return s("\0"),
        // Option+←/→ jumps words, like every macOS text field.
        "left" if m.alt && !m.shift && !m.control => return s("\x1bb"),
        "right" if m.alt && !m.shift && !m.control => return s("\x1bf"),
        "up" => return csi_mod('A'),
        "down" => return csi_mod('B'),
        "right" => return csi_mod('C'),
        "left" => return csi_mod('D'),
        "home" => return csi_mod('H'),
        "end" => return csi_mod('F'),
        "insert" => return tilde(2),
        "delete" => return tilde(3),
        "pageup" => return tilde(5),
        "pagedown" => return tilde(6),
        "f1" => return s("\x1bOP"),
        "f2" => return s("\x1bOQ"),
        "f3" => return s("\x1bOR"),
        "f4" => return s("\x1bOS"),
        f if f.len() > 1 && f.starts_with('f') => {
            let n: u8 = f[1..].parse().ok()?;
            const CODES: [u8; 8] = [15, 17, 18, 19, 20, 21, 23, 24];
            return tilde(*CODES.get((n as usize).checked_sub(5)?)?);
        }
        _ => {}
    }

    // Ctrl+key → C0 control code.
    if m.control && ks.key.chars().count() == 1 {
        let c = ks.key.chars().next()?.to_ascii_lowercase();
        let b = match c {
            'a'..='z' => c as u8 - b'a' + 1,
            '@' | '2' | ' ' => 0,
            '[' | '3' => 0x1b,
            '\\' | '4' => 0x1c,
            ']' | '5' => 0x1d,
            '^' | '6' => 0x1e,
            '_' | '-' | '7' => 0x1f,
            '?' | '8' => 0x7f,
            _ => return None,
        };
        return Some(if m.alt { vec![0x1b, b] } else { vec![b] });
    }

    // Printable text: trust the layout (AZERTY Option+( = '{' etc.).
    if let Some(text) = ks.key_char.as_ref().filter(|t| !t.is_empty()) {
        return Some(text.as_bytes().to_vec());
    }
    if ks.key.chars().count() == 1 {
        let mut out = if m.alt { vec![0x1b] } else { vec![] };
        out.extend(ks.key.as_bytes());
        return Some(out);
    }
    None
}
