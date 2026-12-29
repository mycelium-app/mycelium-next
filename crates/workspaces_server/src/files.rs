//! The files in a chat's folder, for looking at and downloading.
//!
//! An agent can put links into the folder, also while a file is being opened. So
//! the way to a file is worked out first, checked, and then walked again without
//! following any link.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::fd::OwnedFd,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use runtime_protocol::id::Timestamp;
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, statat};
use workspaces_protocol::files::{Entry, Preview, Reply, Request};

use crate::problem::Problem;

const LARGEST_PREVIEW: u64 = 256 * 1024;
/// In base64 it still fits in one message.
const PART: u64 = 512 * 1024;
const MOST_ENTRIES: usize = 5_000;

pub fn answer(folder: &Path, request: &Request) -> Result<Reply, Problem> {
    match request {
        Request::List { path } => Ok(Reply::Entries(list(folder, path)?)),
        Request::Preview { path } => {
            let (file, size) = open_file(folder, path)?;
            Ok(Reply::Preview(preview(file, size).map_err(Problem::File)?))
        }
        Request::Read { path, from } => {
            let (mut file, size) = open_file(folder, path)?;
            let mut bytes = Vec::new();
            file.seek(SeekFrom::Start(*from)).map_err(Problem::File)?;
            file.take(PART)
                .read_to_end(&mut bytes)
                .map_err(Problem::File)?;
            Ok(Reply::Part {
                bytes: STANDARD.encode(bytes),
                size,
            })
        }
    }
}

fn preview(file: File, size: u64) -> io::Result<Preview> {
    let mut bytes = Vec::new();
    file.take(LARGEST_PREVIEW).read_to_end(&mut bytes)?;
    let is_cut = size > LARGEST_PREVIEW;
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            let end = error.utf8_error();
            let is_only_cut = is_cut && end.error_len().is_none();
            if !is_only_cut {
                return Ok(Preview::None { size });
            }

            let mut bytes = error.into_bytes();
            bytes.truncate(end.valid_up_to());
            String::from_utf8(bytes).unwrap_or_default()
        }
    };
    if text.contains('\0') {
        return Ok(Preview::None { size });
    }

    Ok(Preview::Text { text, is_cut })
}

fn list(folder: &Path, path: &str) -> Result<Vec<Entry>, Problem> {
    let (root, place) = place_in(folder, path)?;
    let opened = walk(&root, &place, OFlags::DIRECTORY)?;
    let mut entries = Vec::new();
    for entry in Dir::read_from(&opened).map_err(system)? {
        let entry = entry.map_err(system)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if matches!(name.as_str(), "." | ".." | ".git") {
            continue;
        }

        let Ok(status) = statat(&opened, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        let kind = FileType::from_raw_mode(status.st_mode);
        let is_folder = match kind {
            FileType::Directory => true,
            FileType::Symlink => {
                let target = place_in(&root, &place.join(&name).to_string_lossy());
                target.is_ok_and(|(root, place)| root.join(place).is_dir())
            }
            _ => false,
        };
        let seconds = u64::try_from(status.st_mtime).ok();
        entries.push(Entry {
            name,
            is_folder,
            changed_at: seconds.map(|seconds| Timestamp(seconds * 1_000)),
        });
        if entries.len() == MOST_ENTRIES {
            break;
        }
    }

    entries.sort_by_key(|entry| (!entry.is_folder, entry.name.to_lowercase()));
    Ok(entries)
}

fn open_file(folder: &Path, path: &str) -> Result<(File, u64), Problem> {
    let (root, place) = place_in(folder, path)?;
    let file = File::from(walk(&root, &place, OFlags::NONBLOCK)?);
    let status = file.metadata().map_err(Problem::File)?;
    if !status.is_file() {
        return Err(Problem::File(io::Error::other("it is not a file")));
    }

    Ok((file, status.len()))
}

/// The real folder, and where in it the path leads once links are followed.
pub fn place_in(folder: &Path, path: &str) -> Result<(PathBuf, PathBuf), Problem> {
    let path = Path::new(path);
    let is_plain = path
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    if !is_plain {
        return Err(Problem::Outside);
    }

    let root = folder.canonicalize().map_err(Problem::File)?;
    let place = root.join(path).canonicalize().map_err(Problem::File)?;
    let place = place.strip_prefix(&root).map_err(|_| Problem::Outside)?;
    let place = place.to_owned();
    Ok((root, place))
}

/// Opens a file or folder. Fails if any part of the way is a link by now.
fn walk(root: &Path, place: &Path, how: OFlags) -> Result<OwnedFd, Problem> {
    let folder = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut opened = open(root, folder, Mode::empty()).map_err(system)?;
    let mut parts = place.components().peekable();
    while let Some(part) = parts.next() {
        let is_last = parts.peek().is_none();
        let how = if is_last { how } else { OFlags::DIRECTORY };
        let how = how | OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        opened = openat(&opened, part.as_os_str(), how, Mode::empty()).map_err(system)?;
    }

    Ok(opened)
}

fn system(error: rustix::io::Errno) -> Problem {
    Problem::File(error.into())
}

pub fn changed_at(path: &Path) -> Option<u128> {
    let status = path.symlink_metadata().ok()?;
    let changed: SystemTime = status.modified().ok()?;
    let since = changed.duration_since(UNIX_EPOCH).ok()?;
    Some(since.as_nanos() ^ u128::from(status.len()).rotate_left(64))
}
