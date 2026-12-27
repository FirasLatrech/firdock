// Which of the changes that macOS reports belong together, because a file or folder was moved.
//
// A rename comes as two reports, one for each path, with the number of the file in both. If something is renamed a few
// times in a row, only the last report for each path is left, and those in between lead nowhere. So what counts is
// where the file was first and where it is now. That's certain for all but files with several hard links, which can be
// in several places: there the two reports have to follow right after each other.
use std::collections::HashMap;

/// One path that something was renamed to or from.
#[derive(Clone, Debug)]
pub struct Renamed {
    /// Its place in the order.
    pub id: u64,
    pub file: u64,
    pub path: String,
}

#[derive(PartialEq, Debug)]
pub struct Move {
    pub file: u64,
    pub from: String,
    pub to: String,
    /// Where it was in between, and nothing is now.
    pub through: Vec<String>,
    /// Something else had the new name before.
    pub replaced: bool,
    /// When it left the old path.
    pub id: u64,
}

/// What was moved where, in order. `now` is the number of the file at a path.
pub fn pair(mut renamed: Vec<Renamed>, now: impl Fn(&str) -> Option<u64>) -> Vec<Move> {
    renamed.sort_by_key(|r| r.id);
    let mut files: HashMap<u64, Vec<&Renamed>> = HashMap::new();
    for r in &renamed {
        files.entry(r.file).or_default().push(r);
    }
    let mut moves = Vec::new();
    for (&file, steps) in &files {
        let mut here: Vec<&&Renamed> = steps.iter().filter(|r| now(&r.path) == Some(file)).collect();
        // A name that only changed its case is still found under the old one.
        if here.iter().all(|r| r.path.to_lowercase() == here[0].path.to_lowercase()) {
            here = here.pop().into_iter().collect();
        }
        for to in &here {
            let from = match here.len() {
                1 => steps.iter().find(|r| r.path != to.path),
                _ => steps.iter().find(|r| r.id + 1 == to.id && !here.iter().any(|h| h.path == r.path)),
            };
            if let Some(from) = from {
                let replaced = renamed.iter().any(|r| r.path == to.path && r.file != file);
                let between = steps.iter().filter(|r| here.len() == 1 && r.path != from.path && r.path != to.path && now(&r.path).is_none());
                let through = between.map(|r| r.path.clone()).collect();
                moves.push((to.id, Move { file, from: from.path.clone(), to: to.path.clone(), through, replaced, id: from.id }));
            }
        }
    }
    moves.sort_by_key(|(id, _)| *id);
    moves.into_iter().map(|(_, m)| m).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `reports` are id, file and path, `now` what is where afterwards. Gives `from>to`, with `!` if that replaced something.
    fn paired(reports: &[(u64, u64, &str)], now: &[(&str, u64)]) -> Vec<String> {
        let renamed = reports.iter().map(|&(id, file, path)| Renamed { id, file, path: path.into() }).collect();
        let moves = pair(renamed, |p| now.iter().find(|(q, _)| *q == p).map(|(_, f)| *f));
        moves.iter().map(|m| format!("{}>{}{}", m.from, m.to, if m.replaced { "!" } else { "" })).collect()
    }

    // All of these are what macOS 26 reported.
    #[test]
    fn a_move_is_told_from_its_two_reports() {
        assert_eq!(paired(&[(48, 7, "a"), (49, 7, "b")], &[("b", 7)]), ["a>b"]);
        assert_eq!(paired(&[(48, 7, "a")], &[]), [""; 0], "moved out of sight");
        assert_eq!(paired(&[(48, 7, "a")], &[("a", 7)]), [""; 0], "moved in");
        assert_eq!(paired(&[(69, 8, "tmp"), (70, 8, "target"), (71, 5, "target")], &[("target", 8)]), ["tmp>target!"], "saved by replacing");
        assert_eq!(paired(&[(4, 7, "back"), (8, 7, "x"), (12, 7, "y"), (13, 7, "z")], &[("z", 7)]), ["back>z"], "several in a row");
        assert_eq!(paired(&[(6, 7, "z"), (7, 7, "swap"), (10, 8, "target"), (11, 8, "z"), (14, 7, "swap"), (15, 7, "target")], &[("z", 8), ("target", 7)]), ["target>z!", "z>target!"], "swapped");
        let renamed = [(4, "back"), (8, "x"), (13, "z")].map(|(id, p)| Renamed { id, file: 7, path: p.into() });
        assert_eq!(pair(renamed.to_vec(), |p| (p == "z").then_some(7))[0].through, ["x"]);
        assert_eq!(paired(&[(24, 1, "m1"), (25, 1, "n/1"), (28, 2, "m2"), (29, 2, "n/2")], &[("n/1", 1), ("n/2", 2)]), ["m1>n/1", "m2>n/2"]);
        assert_eq!(paired(&[(60, 7, "n1"), (62, 7, "N1")], &[("n1", 7), ("N1", 7)]), ["n1>N1"], "only its case");
        assert_eq!(paired(&[(16, 2, "b"), (20, 3, "b"), (21, 3, "a"), (22, 2, "a")], &[("a", 3), ("b", 2)]), ["a>b!", "b>a!"], "exchanged at once");
    }

    #[test]
    fn hard_links_are_told_apart() {
        assert_eq!(paired(&[(5, 7, "hard"), (6, 7, "hard2")], &[("hard2", 7), ("target", 7)]), ["hard>hard2"]);
        assert_eq!(paired(&[(5, 7, "a"), (6, 7, "a2"), (9, 7, "b"), (10, 7, "b2")], &[("a2", 7), ("b2", 7)]), ["a>a2", "b>b2"]);
        assert_eq!(paired(&[(5, 7, "a2"), (9, 7, "b"), (10, 7, "b2")], &[("a2", 7), ("b2", 7)]), ["b>b2"]);
    }
}
