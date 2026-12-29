use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use tempfile::NamedTempFile;

/// Replaces the file in one step, so that it is never half written, also if
/// several write it at once. Only the person's user can read it.
pub fn write_private(file: &Path, content: &[u8]) -> Result<()> {
    let folder = file.parent().context("a file without a folder")?;
    fs::create_dir_all(folder)?;
    let mut new = NamedTempFile::new_in(folder)?;
    new.write_all(content)?;
    new.as_file().sync_all()?;
    new.persist(file)?;
    fs::File::open(folder)?.sync_all()?;
    Ok(())
}

/// The full path of the first program of this name in `PATH`.
pub fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    let mut places = env::split_paths(&path);
    let folder = places.find(|folder| folder.join(program).is_file())?;
    Some(folder.canonicalize().ok()?.join(program))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{os::unix::fs::PermissionsExt, thread};

    use super::*;

    #[test]
    fn several_can_write_the_same_file_at_once() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("settings.json");
        let contents = b"abcd".map(|letter| vec![letter; 4096]);

        let target = file.as_path();
        thread::scope(|scope| {
            for content in &contents {
                scope.spawn(move || {
                    for _ in 0..50 {
                        write_private(target, content).unwrap();
                    }
                });
            }
        });

        assert!(contents.contains(&fs::read(&file).unwrap()));
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    }
}
