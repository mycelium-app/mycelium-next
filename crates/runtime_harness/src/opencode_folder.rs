//! What OpenCode finds in a chat's folder and in the folders above it.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::{harness::Harness, settings::chosen, spec::Spec};

/// With these, OpenCode loads no settings and instructions of a project. OpenCode 1
/// only knows the first, and OpenCode 2 prefers the second.
pub(crate) const WITHOUT_PROJECT: [&str; 2] = [
    "OPENCODE_DISABLE_PROJECT_CONFIG",
    "OPENCODE_CONFIG_PROJECT_DISABLE",
];
const OTHER_FILE: &str = "CLAUDE.md";
const FILES: [&str; 2] = ["opencode.json", "opencode.jsonc"];
const FOLDERS: [&str; 12] = [
    "agent", "agents", "command", "commands", "mode", "modes", "plugin", "plugins", "skill",
    "skills", "tool", "tools",
];
/// OpenCode reads only the skills in these. Those in the home are the person's own.
const OF_OTHERS: [&str; 2] = [".agents/skills", ".claude/skills"];

/// The `instructions` for an OpenCode that ignores the project: the files that it would
/// have found itself, and then the person's own entries, where a relative one still
/// means the project.
pub(crate) fn instructions(folder: &Path, home: Option<&Path>, own: &[Value]) -> Vec<Value> {
    let folder = real(folder);
    let root = project_of(&folder);
    let found = instruction_files(&folder, home).into_iter();
    let found = found.map(|file| json!(file.to_string_lossy()));
    let own = own.iter().flat_map(|entry| {
        let relative = entry.as_str().filter(|text| {
            let is_complete = text.starts_with(['/', '~']) || text.contains("://");
            !is_complete
        });
        match relative {
            Some(text) => up_to(&folder, root)
                .map(|place| json!(place.join(text).to_string_lossy()))
                .collect(),
            None => vec![entry.clone()],
        }
    });
    found.chain(own).collect()
}

/// The `instructions` for an OpenCode that uses the project: each `CLAUDE.md` without an
/// `AGENTS.md` beside it, because OpenCode 2 only finds the latter, and then the person's
/// own entries.
pub(crate) fn added_instructions(folder: &Path, home: Option<&Path>, own: &[Value]) -> Vec<Value> {
    let files = instruction_files(&real(folder), home).into_iter();
    let others = files.filter(|file| file.ends_with(OTHER_FILE));
    let others = others.map(|file| json!(file.to_string_lossy()));
    others.chain(own.iter().cloned()).collect()
}

/// One for each folder up to the home or the project. An `AGENTS.md` may not exist yet.
fn instruction_files(folder: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let home = home.map(real).filter(|home| folder.starts_with(home));
    let last = home.as_deref().unwrap_or_else(|| project_of(folder));
    let files = up_to(folder, last).map(|place| {
        let [usual, other] = ["AGENTS.md", OTHER_FILE].map(|name| place.join(name));
        let is_other = !usual.exists() && other.exists();
        if is_other { other } else { usual }
    });
    files.collect()
}

fn project_of(folder: &Path) -> &Path {
    let is_root = |place: &&Path| [".git", ".hg"].iter().any(|it| place.join(it).exists());
    folder.ancestors().find(is_root).unwrap_or(folder)
}

/// The folder and those above it, up to the last one.
fn up_to<'a>(folder: &'a Path, last: &'a Path) -> impl Iterator<Item = &'a Path> {
    let places = folder.ancestors();
    places.take_while(move |place| place.starts_with(last))
}

impl Spec {
    /// Whether the agent is an OpenCode that ignores settings in the chat's folder or a
    /// folder above it, because `folder_settings` is off. Instructions such as
    /// `AGENTS.md` do not count, because OpenCode still gets them.
    pub fn ignores_folder_settings(&self) -> bool {
        let is_off = chosen(self).folder_settings == Some(false);
        let home = env::var_os("HOME").map(PathBuf::from);
        self.harness == Harness::OpenCode
            && is_off
            && has_settings(Path::new(&self.folder), home.as_deref())
    }
}

fn has_settings(folder: &Path, home: Option<&Path>) -> bool {
    let folder = real(folder);
    let home = home.map(real);
    let has_file = |place: &Path| FILES.iter().any(|name| place.join(name).is_file());
    let is_filled = |place: PathBuf| fs::read_dir(place).is_ok_and(|mut it| it.next().is_some());
    folder.ancestors().any(|place| {
        let own = place.join(".opencode");
        let is_home = home.as_deref() == Some(place);
        has_file(place)
            || has_file(&own)
            || FOLDERS.iter().any(|name| is_filled(own.join(name)))
            || !is_home && OF_OTHERS.iter().any(|name| is_filled(place.join(name)))
    })
}

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn write(root: &Path, name: &str) {
        let file = root.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "").unwrap();
    }

    fn folder(root: &Path) -> PathBuf {
        let folder = root.join("home/project/work");
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn instructions_are_found_up_to_the_home_or_the_project() {
        let root = tempfile::tempdir().unwrap();
        let place = real(root.path());
        let folder = folder(&place);
        let files = |home: Option<&Path>, own: &[Value]| -> Vec<String> {
            let files = instructions(&folder, home, own).into_iter();
            let text = files.map(|it| it.as_str().unwrap().to_owned());
            text.map(|it| it.replace(place.to_str().unwrap(), ""))
                .collect()
        };
        let here = "/home/project/work/AGENTS.md";
        assert_eq!(files(None, &[]), [here]);

        write(&place, "home/project/.git/HEAD");
        write(&place, "home/project/CLAUDE.md");
        let above = "/home/project/CLAUDE.md";
        assert_eq!(files(None, &[]), [here, above]);
        assert_eq!(files(Some(&place.join("other")), &[]), [here, above]);

        write(&place, "home/project/AGENTS.md");
        let above = "/home/project/AGENTS.md";
        let home = place.join("home");
        let at_home = "/home/AGENTS.md";
        assert_eq!(files(Some(&home), &[]), [here, above, at_home]);

        let own = [
            "docs/*.md",
            "/etc/rules.md",
            "~/rules.md",
            "https://example.com/a.md",
        ];
        assert_eq!(
            files(Some(&home), &own.map(Value::from)),
            [
                here,
                above,
                at_home,
                "/home/project/work/docs/*.md",
                "/home/project/docs/*.md",
                "/etc/rules.md",
                "~/rules.md",
                "https://example.com/a.md",
            ]
        );
    }

    #[test]
    fn only_a_claude_file_without_an_agents_file_is_added() {
        let root = tempfile::tempdir().unwrap();
        let place = real(root.path());
        let folder = folder(&place);
        let own = [json!("docs/*.md")];
        assert_eq!(added_instructions(&folder, None, &own), own);

        write(&place, "home/project/.git/HEAD");
        write(&place, "home/project/CLAUDE.md");
        write(&place, "home/project/work/CLAUDE.md");
        let above = json!(place.join("home/project/CLAUDE.md"));
        let here = json!(folder.join("CLAUDE.md"));
        let added = added_instructions(&folder, None, &own);
        assert_eq!(added, [here, above.clone(), own[0].clone()]);

        write(&place, "home/project/work/AGENTS.md");
        assert_eq!(added_instructions(&folder, None, &[]), [above]);
    }

    #[test]
    fn only_settings_that_opencode_would_use_count() {
        for (name, counts) in [
            ("project/work/opencode.json", true),
            ("project/opencode.jsonc", true),
            ("project/.opencode/opencode.json", true),
            ("project/.opencode/agents/build.md", true),
            ("project/work/.claude/skills/sail/SKILL.md", true),
            ("project/work/AGENTS.md", false),
            ("project/work/CLAUDE.md", false),
            ("project/work/.claude/settings.json", false),
            ("project/.opencode/package.json", false),
            (".opencode/bin/opencode", false),
            (".agents/skills/sail/SKILL.md", false),
        ] {
            let root = tempfile::tempdir().unwrap();
            let folder = folder(root.path());
            let home = root.path().join("home");
            write(&home, name);
            assert_eq!(has_settings(&folder, Some(&home)), counts, "{name}");
        }
    }
}
