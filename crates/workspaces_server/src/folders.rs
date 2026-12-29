//! The folders of this machine, for choosing where a new workspace works.

use std::{env, fs, path::PathBuf};

use workspaces_protocol::message::Reply;

use crate::problem::Problem;

const MOST_FOLDERS: usize = 2_000;

/// Hidden folders are left out.
pub fn list(path: Option<&str>) -> Result<Reply, Problem> {
    let path = match path {
        Some(path) => PathBuf::from(path),
        None => env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from),
    };
    if !path.is_absolute() {
        return Err(Problem::other("Enter the whole path, starting with /"));
    }

    let path = path.canonicalize().map_err(Problem::File)?;
    let entries = fs::read_dir(&path).map_err(Problem::File)?;
    let mut folders: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .take(MOST_FOLDERS)
        .collect();
    folders.sort_by_key(|name| name.to_lowercase());
    Ok(Reply::Folders {
        path: path.to_string_lossy().into_owned(),
        folders,
    })
}
