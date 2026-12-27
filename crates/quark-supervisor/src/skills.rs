//! The skills Quark ships (`crates/quark-supervisor/skills`).
//!
//! A task started with one gets its files beside its brief, on whatever
//! machine it runs, and the brief says where they are. Nothing goes into the
//! repo's worktree or the user's own skill folders, and any harness can read
//! them.

use std::path::{Path, PathBuf};

/// The environment variable that names a task's skill. A task's launch
/// environment is kept with it, so a relaunch gets the skill too.
pub const ENV: &str = "QUARK_SKILL";

/// The skill that writes a repo's verification driver.
pub const CREATE_VERIFICATION: &str = "create-verification";
/// The skill that keeps one current.
pub const MAINTAIN_VERIFICATION: &str = "maintain-verification";

macro_rules! files {
    ($skill:literal: $($path:literal),+ $(,)?) => {
        &[$(($path, include_str!(concat!("../skills/", $skill, "/", $path)))),+]
    };
}

/// A skill's name with its files: each path in the skill, and its text.
type Skill = (&'static str, &'static [(&'static str, &'static str)]);

const SKILLS: &[Skill] = &[
    (
        CREATE_VERIFICATION,
        files!["create-verification":
            "SKILL.md",
            "LICENSE-pstack",
            "references/feature-map-example/README.md",
            "references/feature-map-example/create-note.md",
            "references/feature-map-example/search.md",
            "references/surfaces/README.md",
            "references/surfaces/cli.md",
            "references/surfaces/data-pipeline.md",
            "references/surfaces/desktop.md",
            "references/surfaces/kubernetes.md",
            "references/surfaces/ml-pipeline.md",
            "references/surfaces/mobile.md",
            "references/surfaces/service.md",
            "references/surfaces/web.md",
        ],
    ),
    (
        MAINTAIN_VERIFICATION,
        files!["maintain-verification": "SKILL.md", "LICENSE-pstack"],
    ),
];

/// The skills' names.
pub fn names() -> impl Iterator<Item = &'static str> {
    SKILLS.iter().map(|(n, _)| *n)
}

/// The files of the skill `name` to write under `dir`, or `None` when Quark
/// ships no such skill.
pub fn files(name: &str, dir: &Path) -> Option<Vec<(PathBuf, String)>> {
    let (_, files) = SKILLS.iter().find(|(n, _)| *n == name)?;
    let root = root(name, dir);
    Some(
        files
            .iter()
            .map(|(path, text)| (root.join(path), text.to_string()))
            .collect(),
    )
}

/// Where the skill `name` is under a launch's directory.
fn root(name: &str, dir: &Path) -> PathBuf {
    dir.join("skills").join(name)
}

/// What the brief says about it.
pub fn note(name: &str, dir: &Path) -> String {
    format!(
        "Do this task with the skill `{name}`. Read {} first and follow it; the paths it names \
         are relative to its folder. It is Quark's own copy: do not add it to the repo.\n",
        root(name, dir).join("SKILL.md").display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on_disk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                on_disk(&path, root, out);
            } else {
                let rel = path.strip_prefix(root).unwrap();
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }

    #[test]
    fn every_file_of_a_skill_ships_and_its_name_is_its_folder() {
        let all = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills");
        let mut folders: Vec<_> = std::fs::read_dir(&all)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        folders.sort();
        assert_eq!(folders, names().collect::<Vec<_>>());
        for (name, files) in SKILLS {
            let root = all.join(name);
            let mut disk = Vec::new();
            on_disk(&root, &root, &mut disk);
            disk.sort();
            let mut shipped: Vec<_> = files.iter().map(|(p, _)| p.to_string()).collect();
            shipped.sort();
            assert_eq!(shipped, disk, "{name}");
            let (_, text) = files.iter().find(|(p, _)| *p == "SKILL.md").unwrap();
            assert!(text.contains(&format!("\nname: {name}\n")), "{name}");
        }
    }

    #[test]
    fn a_skill_goes_beside_the_brief() {
        let dir = Path::new("/state/t1/g1");
        let files = files(MAINTAIN_VERIFICATION, dir).unwrap();
        let skill = dir.join("skills/maintain-verification/SKILL.md");
        assert_eq!(files[0].0, skill);
        assert!(note(MAINTAIN_VERIFICATION, dir).contains(skill.to_str().unwrap()));
        assert!(super::files("nope", dir).is_none());
    }
}
