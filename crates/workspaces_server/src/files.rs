//! The files in a chat's folder, for looking at and downloading.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::fd::OwnedFd,
    path::{Component, Path},
    time::{SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use runtime_client::app::folder::Place;
use rustix::{
    fs::{AtFlags, Mode, OFlags, mkdirat, open, openat, unlinkat},
    io::Errno,
};
use workspaces_protocol::files::{Entry, Preview, Reply, Request};

use crate::problem::Problem;

const LARGEST_PREVIEW: u64 = 256 * 1024;
/// In base64 it still fits in one message.
const PART: u64 = 512 * 1024;
const MOST_ENTRIES: usize = 5_000;

/// Makes a file and the folders on its way, without following links. One that is there
/// already stays as it is.
pub fn create(folder: &Path, path: &str, bytes: &[u8]) -> Result<(), Problem> {
    let mut parts = Vec::new();
    for part in Path::new(path).components() {
        let Component::Normal(name) = part else {
            return Err(Problem::Outside);
        };
        parts.push(name);
    }

    let name = parts.pop().ok_or(Problem::Outside)?;
    let failed = |error: Errno| Problem::File(error.into());
    let way = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut inside: OwnedFd = open(folder, way, Mode::empty()).map_err(failed)?;
    for part in parts {
        match mkdirat(&inside, part, Mode::from_raw_mode(0o755)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(failed(error)),
        }

        inside = openat(&inside, part, way, Mode::empty()).map_err(failed)?;
    }

    let how = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let made = match openat(&inside, name, how, Mode::from_raw_mode(0o644)) {
        Ok(made) => made,
        Err(Errno::EXIST) => return Ok(()),
        Err(error) => return Err(failed(error)),
    };
    let written = File::from(made).write_all(bytes);
    if let Err(error) = written {
        let _ = unlinkat(&inside, name, AtFlags::empty());
        return Err(Problem::File(error));
    }

    Ok(())
}

pub fn answer(folder: &Path, request: &Request) -> Result<Reply, Problem> {
    match request {
        Request::List { path } => Ok(Reply::Entries(list(folder, path)?)),
        Request::Preview { path } => {
            let (file, size) = Place::find(folder, path)?.open()?;
            Ok(Reply::Preview(preview(file, size).map_err(Problem::File)?))
        }
        Request::Read { path, from } => {
            let (mut file, size) = Place::find(folder, path)?.open()?;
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
    let found = Place::find(folder, path)?.list(MOST_ENTRIES)?;
    let shown = found.into_iter().filter(|found| found.name != ".git");
    let entries = shown.map(|found| Entry {
        name: found.name,
        is_folder: found.is_folder,
        changed_at: found.changed_at,
    });
    Ok(entries.collect())
}

pub fn changed_at(path: &Path) -> Option<u128> {
    let status = path.symlink_metadata().ok()?;
    let changed: SystemTime = status.modified().ok()?;
    let since = changed.duration_since(UNIX_EPOCH).ok()?;
    Some(since.as_nanos() ^ u128::from(status.len()).rotate_left(64))
}
