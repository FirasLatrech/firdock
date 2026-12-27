// What the setup has changed, and what was there before. It holds just enough to give that back.
use super::mac::Mac;
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

const MADE: &str = "made";

pub struct Record {
    file: PathBuf,
    kept: Map<String, Value>,
}

impl Record {
    pub fn load(home: &str) -> Record {
        let file = Path::new(home).join("setup.json");
        let kept = fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Record { file, kept }
    }

    fn save(&self) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("{}: {}", self.file.display(), super::mac::reason(&e));
        if self.kept.is_empty() {
            return if self.file.exists() { fs::remove_file(&self.file).map_err(failed) } else { Ok(()) };
        }
        let new = self.file.with_extension("new");
        fs::write(&new, serde_json::to_string_pretty(&self.kept).unwrap_or_default()).and_then(|_| fs::rename(&new, &self.file)).map_err(failed)
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.kept.get(key)
    }

    /// Remembers what was there before the first change. Doing a step twice mustn't replace that by what
    /// Firdock itself has put there.
    pub fn keep(&mut self, key: &str, before: Value) -> Result<(), String> {
        self.kept.entry(key).or_insert(before);
        self.save()
    }

    pub fn add(&mut self, key: &str, item: &str) -> Result<(), String> {
        let list = self.kept.entry(key).or_insert(json!([]));
        if let Some(l) = list.as_array_mut().filter(|l| !l.iter().any(|x| x == item)) {
            l.push(item.into());
        }
        self.save()
    }

    pub fn drop(&mut self, key: &str, item: &str) -> Result<(), String> {
        let left: Vec<String> = self.list(key).into_iter().filter(|x| x != item).collect();
        match left.is_empty() {
            true => self.kept.remove(key),
            false => self.kept.insert(key.into(), json!(left)),
        };
        self.save()
    }

    pub fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }

    pub fn list(&self, key: &str) -> Vec<String> {
        self.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
    }

    pub fn take(&mut self, key: &str) -> Result<Option<Value>, String> {
        let old = self.kept.remove(key);
        self.save()?;
        Ok(old)
    }

    /// Writes a file, and remembers it and its folders if they weren't there.
    pub fn write(&mut self, mac: &Mac, file: &Path, text: &str, mode: u32) -> Result<(), String> {
        if let Some(folder) = file.parent() {
            self.folder(mac, folder)?;
        }
        if file.symlink_metadata().is_err() {
            self.add(MADE, &file.display().to_string())?;
        }
        mac.write(file, text, mode)
    }

    pub fn folder(&mut self, mac: &Mac, folder: &Path) -> Result<(), String> {
        let missing: Vec<&Path> = folder.ancestors().take_while(|f| !f.exists()).collect();
        for f in missing.into_iter().rev() {
            mac.make_folder(f)?;
            self.add(MADE, &f.display().to_string())?;
        }
        Ok(())
    }

    /// Takes away the files and folders that the setup made, as far as nothing is in them any more.
    pub fn tidy(&mut self, mac: &Mac) -> Result<(), String> {
        let mut left = self.list(MADE);
        for f in self.list(MADE).iter().rev() {
            let path = Path::new(f);
            let empty = fs::read_to_string(path).is_ok_and(|t| matches!(t.trim(), "" | "{}"));
            let gone = if path.is_dir() { mac.remove_folder(path) } else { !path.exists() || (empty && mac.remove(path).is_ok()) };
            if gone {
                left.retain(|x| x != f);
            }
        }
        if left.is_empty() {
            return self.take(MADE).map(|_| ());
        }
        self.kept.insert(MADE.into(), json!(left));
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::mac::tests::fake;

    #[test]
    fn what_was_made_goes_once_it_is_empty() {
        let mac = fake("record");
        let home = mac.home.clone();
        let mut r = Record::load(&home);
        let (file, other) = (mac.at("/home/.docker/contexts/meta/x/meta.json"), mac.at("/home/.docker/config.json"));
        r.write(&mac, &file, "{}", 0o644).unwrap();
        r.write(&mac, &other, "{\"auths\": {}}", 0o600).unwrap();
        // Read again, as by the next command.
        let mut r = Record::load(&home);
        r.tidy(&mac).unwrap();
        assert!(!mac.at("/home/.docker/contexts").exists() && other.exists(), "a file with something in it stays, and so does its folder");
        mac.remove(&other).unwrap();
        r.tidy(&mac).unwrap();
        assert_eq!(fs::read_dir(&home).unwrap().count(), 0, "not even the record is left");
    }

    #[test]
    fn the_first_state_is_the_one_that_counts() {
        let mac = fake("keep");
        let mut r = Record::load(&mac.home);
        r.keep("current", json!("kiri")).unwrap();
        r.keep("current", json!("firdock")).unwrap();
        r.add("trusted", "A").unwrap();
        r.add("trusted", "A").unwrap();
        let mut r = Record::load(&mac.home);
        assert_eq!((r.list("trusted").len(), r.take("current").unwrap()), (1, Some(json!("kiri"))));
        assert_eq!(r.take("current").unwrap(), None);
    }
}
