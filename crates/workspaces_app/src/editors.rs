//! The editors of code on this computer.

use std::{
    env, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

/// The name of each, and the program that opens a folder in it.
const KNOWN: [(&str, &str); 10] = [
    ("Visual Studio Code", "code"),
    ("VSCodium", "codium"),
    ("Cursor", "cursor"),
    ("Zed", "zed"),
    ("Zed", "zeditor"),
    ("IntelliJ IDEA", "idea"),
    ("RustRover", "rustrover"),
    ("WebStorm", "webstorm"),
    ("PyCharm", "pycharm"),
    ("Sublime Text", "subl"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Editor {
    pub name: &'static str,
    program: PathBuf,
}

/// Those that are installed.
pub fn installed() -> Vec<Editor> {
    let path = env::var_os("PATH").unwrap_or_default();
    let folders: Vec<PathBuf> = env::split_paths(&path).collect();
    find(&folders)
}

fn find(folders: &[PathBuf]) -> Vec<Editor> {
    let mut editors: Vec<Editor> = Vec::new();
    for (name, program) in KNOWN {
        let mut places = folders.iter().map(|folder| folder.join(program));
        let place = places.find(|place| place.is_file());
        if let Some(program) = place
            && editors.iter().all(|editor| editor.name != name)
        {
            editors.push(Editor { name, program });
        }
    }

    editors
}

impl Editor {
    pub fn open(&self, path: &Path) -> io::Result<()> {
        let mut child = Command::new(&self.program)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        thread::spawn(move || child.wait());
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn an_editor_with_two_names_is_found_once() {
        let folder = tempfile::tempdir().unwrap();
        for program in ["zed", "zeditor", "code"] {
            fs::write(folder.path().join(program), "").unwrap();
        }

        let found = find(&[folder.path().to_owned()]);
        let names: Vec<_> = found.iter().map(|editor| editor.name).collect();
        assert_eq!(names, ["Visual Studio Code", "Zed"]);
    }
}
