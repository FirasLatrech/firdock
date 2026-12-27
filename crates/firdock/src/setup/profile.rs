// The line that puts Firdock's folder of commands at the end of the PATH, in the file the user's shell reads for a
// new terminal window. At the end, so a docker command that someone has installed themselves always comes first.
use super::mac::Mac;
use std::path::{Path, PathBuf};

/// How the line is found again, even after someone has changed it.
fn mark() -> String {
    format!("{}'s command line tools", crate::channel::name())
}

/// None for a shell we don't know.
fn line(shell: &str, folder: &str) -> Option<String> {
    let line = match shell {
        "zsh" | "bash" => format!("export PATH=\"$PATH:{folder}\""),
        "fish" => format!("set -gx PATH $PATH \"{folder}\""),
        _ => return None,
    };
    Some(format!("{line} # {}", mark()))
}

pub fn has_line(text: &str) -> bool {
    text.contains(&mark())
}

fn with_line(text: &str, line: &str) -> String {
    match text.is_empty() || text.ends_with('\n') {
        true => format!("{text}{line}\n"),
        // A file without a last line break is one again once the line is gone.
        false => format!("{text}\n{line}"),
    }
}

pub fn without_line(text: &str) -> String {
    let mark = mark();
    let mut out = String::with_capacity(text.len());
    for l in text.split_inclusive('\n').filter(|l| !l.contains(&mark)) {
        out.push_str(l);
    }
    if !text.ends_with('\n') && text.lines().last().is_some_and(|l| l.contains(&mark)) {
        out.pop();
    }
    out
}

/// The file, and the line for it.
pub fn place(mac: &Mac, folder: &str) -> Result<(PathBuf, String), String> {
    let shell = Path::new(&mac.shell).file_name().unwrap_or_default().to_string_lossy().into_owned();
    // A home written out in full wouldn't fit another Mac that shares this file.
    let folder = folder.strip_prefix(&mac.home).map_or(folder.to_string(), |rest| format!("$HOME{rest}"));
    let line = line(&shell, &folder).ok_or(format!("Firdock doesn't know your shell ({}). Add {folder} to its PATH yourself.", mac.shell))?;
    let home = PathBuf::from(&mac.home);
    let file = match shell.as_str() {
        "zsh" => mac.quick_answer("printf %s \"$ZDOTDIR\"").map_or(home, PathBuf::from).join(".zprofile"),
        "fish" => mac.quick_answer("printf %s $__fish_config_dir").map_or(home.join(".config/fish"), PathBuf::from).join("conf.d/firdock.fish"),
        // bash reads only the first of these, so a new one would silence the others.
        _ => [".bash_profile", ".bash_login", ".profile"].map(|f| home.join(f)).into_iter().find(|f| f.exists()).unwrap_or(home.join(".bash_profile")),
    };
    Ok((file, line))
}

/// What's in the file with the line added, or None if it's there already.
pub fn added(text: &str, line: &str) -> Option<String> {
    (!has_line(text)).then(|| with_line(text, line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::mac::tests::fake;
    use std::fs;

    #[test]
    fn the_line_comes_and_goes_without_a_trace() {
        let l = line("zsh", "$HOME/.firdock/bin").unwrap();
        for text in ["", "\n", "a\n", "a", "a\n\n", "# x\nexport PATH=/y", "ends with\r\n"] {
            let on = added(text, &l).unwrap();
            assert!(on.contains(&l) && added(&on, &l).is_none());
            assert_eq!(without_line(&on), text, "{text:?}");
        }
        // Someone has gone on writing after it.
        assert_eq!(without_line(&format!("a\n{l}\nb")), "a\nb");
        assert_eq!(without_line("nothing of ours"), "nothing of ours");
    }

    #[test]
    fn each_shell_has_its_file() {
        let mut mac = fake("profile");
        let folder = format!("{}/.firdock/bin", mac.home);
        let at = |mac: &Mac| place(mac, &folder).map(|(f, l)| (f.strip_prefix(&mac.home).unwrap().display().to_string(), l));
        assert_eq!(at(&mac).unwrap(), (".zprofile".into(), format!("export PATH=\"$PATH:$HOME/.firdock/bin\" # {}", mark())));
        fs::write(mac.at("/home/.zshenv"), "ZDOTDIR=$HOME/.config/zsh").unwrap();
        assert_eq!(at(&mac).unwrap().0, ".config/zsh/.zprofile");
        mac.0.shell = "/bin/bash".into();
        assert_eq!(at(&mac).unwrap().0, ".bash_profile");
        fs::write(mac.at("/home/.profile"), "").unwrap();
        assert_eq!(at(&mac).unwrap().0, ".profile");
        mac.0.shell = "/opt/homebrew/bin/fish".into();
        let (file, line) = at(&mac).unwrap();
        assert_eq!((file.as_str(), line.starts_with("set -gx PATH $PATH \"$HOME/.firdock/bin\" #")), (".config/fish/conf.d/firdock.fish", true));
        mac.0.shell = "/bin/tcsh".into();
        assert!(at(&mac).unwrap_err().contains("yourself"));
    }
}
