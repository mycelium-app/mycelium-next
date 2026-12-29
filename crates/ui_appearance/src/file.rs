use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde_json::{Map, Value};
use tempfile::NamedTempFile;

/// Where every app keeps the choice, or `None` if the person has no home folder.
pub fn default_file() -> Option<PathBuf> {
    let chosen = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let folder = chosen
        .filter(|folder| folder.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".config")))?;
    Some(folder.join("mycelium-runtime/appearance.json"))
}

/// Every option in the file. What cannot be read is left out.
pub(crate) fn read(file: &Path) -> io::Result<Map<String, Value>> {
    match fs::read(file) {
        Ok(text) => Ok(serde_json::from_slice(&text).unwrap_or_default()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(error),
    }
}

/// Puts these options in the file, and leaves the rest of it as it is.
/// Returns everything in the file.
pub(crate) fn save(file: &Path, options: &Map<String, Value>) -> io::Result<Map<String, Value>> {
    let folder = file.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(folder)?;
    let one_app_at_a_time = File::create(file.with_extension("lock"))?;
    one_app_at_a_time.lock()?;
    let mut stored = read(file)?;
    stored.extend(options.clone());
    let mut new = NamedTempFile::new_in(folder)?;
    serde_json::to_writer_pretty(&mut new, &stored)?;
    new.write_all(b"\n")?;
    new.persist(file)?;
    Ok(stored)
}
