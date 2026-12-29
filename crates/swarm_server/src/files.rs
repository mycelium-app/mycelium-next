//! The files of an agent's chat, for a person to look at.
//!
//! The agent can put links into the folder, also while a file is being opened. So
//! the way to a file is worked out first, checked, and then walked again without
//! following any link.

use std::{
    fs::File as Opened,
    io::{self, Read},
    os::fd::OwnedFd,
    path::{Component, Path, PathBuf},
};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, statat};
use swarm_protocol::window::File;
use tokio::task::spawn_blocking;

const MOST_FILES: usize = 1000;
const LONGEST_TEXT: u64 = 256 * 1024;
const NOT_THERE: &str = "This file is not there any more.";
const OUTSIDE: &str = "This is outside the folder of the agent.";

/// What is in a folder below `root`, folders first.
pub async fn list(root: &Path, folder: &str) -> Result<Vec<File>, String> {
    let (root, folder) = (root.to_owned(), folder.to_owned());
    in_background(move || {
        let opened = walk(&root, &folder, OFlags::DIRECTORY)?;
        let mut files = Vec::new();
        for entry in Dir::read_from(&opened)? {
            let entry = entry?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }

            let about = statat(&opened, name, AtFlags::SYMLINK_NOFOLLOW);
            let kind = about.map(|about| FileType::from_raw_mode(about.st_mode));
            files.push(File {
                is_folder: kind == Ok(FileType::Directory),
                name: name.to_string_lossy().into_owned(),
            });
            if files.len() == MOST_FILES {
                break;
            }
        }

        files.sort_by(|one, other| {
            (!one.is_folder, &one.name).cmp(&(!other.is_folder, &other.name))
        });
        Ok(files)
    })
    .await
}

/// `None` if the file is not text, or too long to show.
pub async fn read(root: &Path, path: &str) -> Result<Option<String>, String> {
    let (root, path) = (root.to_owned(), path.to_owned());
    in_background(move || {
        let file = Opened::from(walk(&root, &path, OFlags::NONBLOCK)?);
        let about = file.metadata()?;
        if !about.is_file() || about.len() > LONGEST_TEXT {
            return Ok(None);
        }

        let mut bytes = Vec::new();
        file.take(LONGEST_TEXT).read_to_end(&mut bytes)?;
        Ok(String::from_utf8(bytes).ok())
    })
    .await
}

async fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, String> {
    let done = spawn_blocking(work).await.map_err(|_| NOT_THERE)?;
    done.map_err(|error| {
        let is_outside = error.kind() == io::ErrorKind::InvalidInput;
        if is_outside { OUTSIDE } else { NOT_THERE }.to_owned()
    })
}

/// Opens what the path leads to inside the folder. Fails if a part of the way has
/// become a link meanwhile.
fn walk(root: &Path, path: &str, how: OFlags) -> io::Result<OwnedFd> {
    let (root, place) = place_in(root, Path::new(path))?;
    let always = OFlags::RDONLY | OFlags::CLOEXEC;
    let mut opened = open(&root, always | OFlags::DIRECTORY, Mode::empty())?;
    let mut parts = place.components().peekable();
    while let Some(part) = parts.next() {
        let how = if parts.peek().is_none() {
            how
        } else {
            OFlags::DIRECTORY
        };
        let how = always | how | OFlags::NOFOLLOW;
        opened = openat(&opened, part.as_os_str(), how, Mode::empty())?;
    }

    Ok(opened)
}

/// The real folder, and where in it the path leads once links are followed.
fn place_in(root: &Path, path: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let is_plain = path
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    let root = root.canonicalize()?;
    let real = root.join(path).canonicalize()?;
    match real.strip_prefix(&root) {
        Ok(place) if is_plain => {
            let place = place.to_owned();
            Ok((root, place))
        }
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}
