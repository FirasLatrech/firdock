// Puts Firdock's cluster into a kubeconfig and takes it out again, without changing a byte of anything else.
//
// These files are often written by hand, linked from somewhere else or shared by several tools, so this works on
// their lines instead of reading and writing them as YAML. What isn't laid out the usual way is refused.
use std::io::Write;
use std::ops::Range;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LISTS: [&str; 3] = ["clusters", "contexts", "users"];
const LOCK_TRIES: u32 = 20;

/// Our cluster as kubectl knows it. It leads to the files with the keys, so it stays right when they change.
pub struct Entry {
    pub name: String,
    pub server: String,
    /// The folder with `ca.crt`, `client.crt` and `client.key`.
    pub keys: String,
}

fn quoted(s: &str) -> String {
    let plain = s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b));
    if plain { s.into() } else { serde_json::Value::from(s).to_string() }
}

impl Entry {
    fn items(&self) -> [String; 3] {
        let (name, file) = (&self.name, |f: &str| quoted(&format!("{}/{f}", self.keys)));
        [
            format!("- cluster:\n    certificate-authority: {}\n    server: {}\n  name: {name}\n", file("ca.crt"), self.server),
            format!("- context:\n    cluster: {name}\n    user: {name}\n  name: {name}\n"),
            format!("- name: {name}\n  user:\n    client-certificate: {}\n    client-key: {}\n", file("client.crt"), file("client.key")),
        ]
    }

    /// A kubeconfig with nothing else in it.
    pub fn alone(&self) -> String {
        let [cluster, context, user] = self.items();
        format!("apiVersion: v1\nkind: Config\nclusters:\n{cluster}contexts:\n{context}users:\n{user}current-context: {}\n", self.name)
    }
}

struct List {
    key: usize,
    /// Where its value is in that line, if it's written there.
    value: Range<usize>,
    indent: usize,
    items: Vec<(Range<usize>, String)>,
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// Blank lines and comments belong to nothing.
fn silent(line: &str) -> bool {
    let l = line.trim();
    l.is_empty() || l.starts_with('#')
}

fn is_item(line: &str) -> bool {
    line.trim_start_matches(' ').strip_prefix('-').is_some_and(|r| r.starts_with([' ', '\n', '\r']) || r.is_empty())
}

fn scalar(s: &str) -> Option<String> {
    let s = s.trim();
    match s.chars().next()? {
        '"' => serde_json::from_str(&s[..s.rfind('"')? + 1]).ok(),
        '\'' => Some(s[1..].rsplit_once('\'')?.0.replace("''", "'")),
        _ => Some(s.split(" #").next()?.trim().to_string()),
    }
}

fn item_name(lines: &[&str]) -> Option<String> {
    let first = lines[0].replacen('-', " ", 1);
    let column = std::iter::once(first.as_str()).chain(lines[1..].iter().copied()).find(|l| !silent(l)).map(indent)?;
    std::iter::once(first.as_str()).chain(lines[1..].iter().copied()).filter(|l| indent(l) == column).find_map(|l| scalar(l[column..].strip_prefix("name:")?))
}

fn find_list(lines: &[&str], key: &str) -> Result<Option<List>, String> {
    let mut at = lines.iter().enumerate().filter_map(|(i, l)| Some((i, l.strip_prefix(key)?.strip_prefix(':')?)));
    let Some((key_line, rest)) = at.next() else { return Ok(None) };
    if at.next().is_some() {
        return Err(format!("`{key}` is in it twice"));
    }
    let inline = rest.split(" #").next().unwrap_or("").trim();
    let from = key.len() + 1;
    let value = match inline {
        "" => from..from,
        "[]" | "null" | "~" => from..from + rest.find(inline).unwrap_or(0) + inline.len(),
        _ => return Err(format!("`{key}` is written in one line")),
    };
    let end = (key_line + 1..lines.len()).find(|i| !silent(lines[*i]) && indent(lines[*i]) == 0 && !is_item(lines[*i])).unwrap_or(lines.len());
    let body: Vec<usize> = (key_line + 1..end).filter(|i| !silent(lines[*i])).collect();
    let Some(first) = body.first() else { return Ok(Some(List { key: key_line, value, indent: 0, items: vec![] })) };
    let column = indent(lines[*first]);
    if !is_item(lines[*first]) || !inline.is_empty() {
        return Err(format!("`{key}` isn't a plain list"));
    }
    let starts: Vec<usize> = body.iter().copied().filter(|i| indent(lines[*i]) == column && is_item(lines[*i])).collect();
    let items = starts.iter().enumerate().map(|(n, start)| {
        let next = starts.get(n + 1).copied().unwrap_or(end);
        // What stands between two items stays when one of them goes.
        let last = body.iter().copied().take_while(|i| *i < next).last().unwrap_or(*start);
        (*start..last + 1, item_name(&lines[*start..last + 1]).unwrap_or_default())
    });
    Ok(Some(List { key: key_line, value, indent: column, items: items.collect() }))
}

fn split(text: &str) -> Result<Vec<&str>, String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut told = lines.iter().filter(|l| !silent(l)).peekable();
    if told.peek().is_some_and(|l| l.starts_with("---")) {
        told.next();
    }
    if told.peek().is_some_and(|l| l.trim_start().starts_with('{')) {
        return Err("it's JSON".into());
    }
    if told.any(|l| l.starts_with("---") || l.starts_with("...") || l.starts_with(['"', '\'', '?'])) {
        return Err("it isn't laid out the way kubectl does it".into());
    }
    Ok(lines)
}

/// Puts `item` in the list, or takes ours out of it.
fn change(text: &str, key: &str, name: &str, ours: &str, item: Option<&str>) -> Result<String, String> {
    let lines = split(text)?;
    let ending = if lines.first().is_some_and(|l| l.ends_with("\r\n")) { "\r\n" } else { "\n" };
    let with = |indent: usize| item.unwrap_or("").lines().map(|l| format!("{}{l}{ending}", " ".repeat(indent))).collect::<String>();
    let Some(list) = find_list(&lines, key)? else {
        let gap = if text.is_empty() || text.ends_with('\n') { "" } else { ending };
        return Ok(if item.is_some() { format!("{text}{gap}{key}:{ending}{}", with(0)) } else { text.into() });
    };
    let whole = |r: Range<usize>| lines[r].concat();
    let key_line = |value: &str| format!("{}{value}{}", &lines[list.key][..list.value.start], &lines[list.key][list.value.end..]);
    let Some((mine, _)) = list.items.iter().find(|(_, n)| n == name) else {
        if item.is_none() {
            return Ok(text.into());
        }
        let after = list.items.last().map_or(list.key + 1, |(r, _)| r.end);
        let gap = if whole(0..after).ends_with('\n') { "" } else { ending };
        return Ok(format!("{}{}{}{gap}{}{}", whole(0..list.key), key_line(""), whole(list.key + 1..after), with(list.indent), whole(after..lines.len())));
    };
    // Contexts only name the other two, so they can't tell whose they are.
    if key != "contexts" && !whole(mine.clone()).contains(ours) {
        return Err(format!("there's another `{name}` in its {key}, which isn't Firdock's. Rename that one first"));
    }
    let value = if item.is_none() && list.items.len() == 1 { " []" } else { "" };
    Ok(format!("{}{}{}{}{}", whole(0..list.key), key_line(value), whole(list.key + 1..mine.start), with(list.indent), whole(mine.end..lines.len())))
}

pub fn add(text: &str, entry: &Entry) -> Result<String, String> {
    let start = if text.trim().is_empty() { "apiVersion: v1\nkind: Config\n" } else { text };
    LISTS.iter().zip(entry.items()).try_fold(start.to_string(), |t, (key, item)| change(&t, key, &entry.name, &entry.keys, Some(&item)))
}

pub fn remove(text: &str, entry: &Entry) -> Result<String, String> {
    LISTS.iter().try_fold(text.to_string(), |t, key| change(&t, key, &entry.name, &entry.keys, None))
}

/// The file that kubectl would put a new context in.
pub fn users_file() -> Option<PathBuf> {
    let list: Vec<PathBuf> = std::env::var_os("KUBECONFIG").iter().flat_map(std::env::split_paths).filter(|p| !p.as_os_str().is_empty()).collect();
    list.iter().find(|p| p.exists()).or(list.last()).cloned().or_else(|| Some(PathBuf::from(crate::channel::user_home()).join(".kube/config")))
}

/// Like kubectl's own lock, so the two don't overwrite each other's changes.
struct Lock(PathBuf);

impl Lock {
    fn take(file: &Path) -> Result<Lock, String> {
        let lock = PathBuf::from(format!("{}.lock", file.display()));
        for _ in 0..LOCK_TRIES {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
                Ok(_) => return Ok(Lock(lock)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => return Err(format!("{}: {e}", lock.display())),
            }
        }
        Err(format!("another program is changing it. If that isn't so, delete {}", lock.display()))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Changes a file all at once or not at all. Says whether there was anything to change.
pub fn edit(file: &Path, change: impl Fn(&str) -> Result<String, String>) -> Result<bool, String> {
    let show = |e: std::io::Error| e.to_string();
    if let Some(dir) = file.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(show)?;
    }
    let _lock = Lock::take(file)?;
    // A link stays one.
    let real = std::fs::canonicalize(file).unwrap_or(file.into());
    let old = match std::fs::read_to_string(&real) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(show(e)),
    };
    let new = change(&old)?;
    if new == old {
        return Ok(false);
    }
    let mode = std::fs::metadata(&real).map_or(0o600, |m| m.permissions().mode() & 0o777);
    let tmp = PathBuf::from(format!("{}.firdock", real.display()));
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(new.as_bytes())?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        std::fs::rename(&tmp, &real)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        show(e)
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us(server: &str) -> Entry {
        Entry { name: "firdock".into(), server: server.into(), keys: "/Users/me/.firdock/k8s".into() }
    }

    static US: std::sync::LazyLock<Entry> = std::sync::LazyLock::new(|| us("https://127.0.0.1:1"));

    // As kubectl writes it, with an entry whose own list starts further right.
    const KUBECTL: &str = "apiVersion: v1\nclusters:\n- cluster:\n    server: https://a\n  name: a\ncontexts:\n- context:\n    cluster: a\n    user: a\n  name: a\ncurrent-context: a\nkind: Config\npreferences: {}\nusers:\n- name: a\n  user:\n    exec:\n      args:\n      - --name\n      - firdock\n      command: aws\n";

    // By hand: comments, another indentation and order, quotes, no newline at the end.
    const BY_HAND: &str = "# mine\n---\nkind: Config\nusers: [] # none yet\n\nclusters:   # all of them\n    # the first\n    -   name: \"b\"\n        cluster: {server: https://b}\n\n    # the second\n    - cluster:\n        server: https://c\n      name: 'c'\n\n# the end\ncontexts:\n  - name: b\n    context:\n      cluster: b";

    #[test]
    fn only_our_lines_come_and_go() {
        for text in [KUBECTL, BY_HAND, &KUBECTL.replace('\n', "\r\n")] {
            let with = add(text, &US).unwrap();
            assert_eq!(add(&with, &US).unwrap(), with, "a second time changes nothing");
            let mut rest: Vec<&str> = with.lines().collect();
            for l in US.items().iter().flat_map(|i| i.lines()) {
                let at = rest.iter().rposition(|r| r.trim() == l.trim()).unwrap_or_else(|| panic!("{l} is missing in\n{with}"));
                rest.remove(at);
            }
            let same = |t: &str| t.replace("users: []", "users:").lines().map(String::from).collect::<Vec<_>>();
            assert_eq!(rest, same(text));
            assert_eq!(remove(&with, &US).unwrap().trim_end(), text.trim_end());
            assert_eq!(with.contains("\r\n"), text.contains("\r\n"));
            assert!(with.matches("\r\n").count() == 0 || with.matches('\n').count() == with.matches("\r\n").count());
        }
    }

    #[test]
    fn new_items_look_like_their_neighbours() {
        let with = add(BY_HAND, &US).unwrap();
        assert!(with.contains("      name: 'c'\n    - cluster:\n        certificate-authority: /Users/me/.firdock/k8s/ca.crt\n        server: https://127.0.0.1:1\n      name: firdock\n\n# the end\n"), "{with}");
        assert!(with.contains("users: # none yet\n- name: firdock\n  user:\n"), "{with}");
        assert!(with.ends_with("      cluster: b\n  - context:\n      cluster: firdock\n      user: firdock\n    name: firdock\n"), "{with}");
        assert!(remove(&with, &US).unwrap().contains("users: [] # none yet\n"));
    }

    #[test]
    fn a_change_replaces_only_ours() {
        let with = add(KUBECTL, &US).unwrap();
        let moved = add(&with, &us("https://127.0.0.1:2")).unwrap();
        assert_eq!(moved, with.replace("127.0.0.1:1", "127.0.0.1:2"));
        assert!(!moved.contains("current-context: firdock"));
    }

    #[test]
    fn files_with_nothing_in_them() {
        let fresh = add("", &US).unwrap();
        assert!(fresh.starts_with("apiVersion: v1\nkind: Config\nclusters:\n- cluster:\n") && !fresh.contains("current-context"));
        assert_eq!(remove(&fresh, &US).unwrap(), "apiVersion: v1\nkind: Config\nclusters: []\ncontexts: []\nusers: []\n");
        let nulls = "apiVersion: v1\nclusters: null\ncontexts: null\ncurrent-context: \"\"\nkind: Config\nusers: null\n";
        assert!(add(nulls, &US).unwrap().starts_with("apiVersion: v1\nclusters:\n- cluster:\n"));
        assert_eq!(US.alone().matches("firdock\n").count(), 6);
        assert_eq!(quoted("/Users/my name/k8s"), "\"/Users/my name/k8s\"");
    }

    #[test]
    fn what_is_unclear_stays_as_it_is() {
        for text in [
            "{\"kind\": \"Config\"}",
            "clusters: [{name: a}]\n",
            "clusters:\n  a: b\n",
            "clusters: []\nclusters: []\n",
            "kind: Config\n---\nkind: Config\n",
            "\"clusters\": []\n",
        ] {
            assert!(add(text, &US).is_err(), "{text}");
        }
        let taken = "clusters:\n- name: firdock\n  cluster:\n    server: https://elsewhere\n";
        assert!(add(taken, &US).unwrap_err().contains("isn't Firdock's"));
        assert!(remove(taken, &US).is_err());
    }

    #[test]
    fn files_keep_their_mode_and_links() {
        let dir = std::env::temp_dir().join(format!("firdock-kubeconfig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (link, real) = (dir.join("kube/config"), dir.join("dotfiles-config"));
        std::fs::create_dir_all(dir.join("kube")).unwrap();
        std::fs::write(&real, KUBECTL).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(edit(&link, |t| add(t, &US)).unwrap() && !edit(&link, |t| add(t, &US)).unwrap());
        assert!(link.is_symlink() && std::fs::read_to_string(&real).unwrap().contains("name: firdock"));
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        std::fs::write(dir.join("kube/config.lock"), "").unwrap();
        assert!(edit(&link, |t| remove(t, &US)).unwrap_err().contains("config.lock"));
        std::fs::remove_file(dir.join("kube/config.lock")).unwrap();
        assert!(edit(&dir.join("new/config"), |t| add(t, &US)).unwrap());
        assert_eq!(std::fs::metadata(dir.join("new/config")).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(dir.join("new")).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
