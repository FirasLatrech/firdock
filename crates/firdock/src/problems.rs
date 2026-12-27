// What's wrong right now and what to do about it, for `firdock status`, the app and the log.
use std::collections::BTreeMap;
use std::sync::Mutex;

#[derive(Default)]
pub struct Problems(Mutex<BTreeMap<String, String>>);

impl Problems {
    /// `about` tells problems apart. The log hears of each one once, however its words change while it lasts.
    pub fn found(&self, about: &str, text: String) {
        if self.0.lock().unwrap().insert(about.into(), text.clone()).is_none() {
            eprintln!("{text}");
        }
    }

    pub fn solved(&self, about: &str, text: &str) {
        if self.0.lock().unwrap().remove(about).is_some() {
            eprintln!("{text}");
        }
    }

    pub fn list(&self) -> Vec<String> {
        self.0.lock().unwrap().values().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_problem_stays_until_its_solved() {
        let p = Problems::default();
        p.found("disk", "2 GB left".into());
        p.found("disk", "1 GB left".into());
        p.found("port 80", "taken".into());
        assert_eq!(p.list(), ["1 GB left", "taken"]);
        p.solved("disk", "there's space again");
        p.solved("disk", "there's space again");
        assert_eq!(p.list(), ["taken"]);
    }
}
