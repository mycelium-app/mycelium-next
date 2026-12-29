//! Reads files that somebody else may have put there.

use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use rustix::{
    fs::{Mode, OFlags, open},
    io::Errno,
};

/// The text of a regular file of at most this many bytes. Never follows a link in the
/// last part of the path, and never waits for a pipe. Only what can never be read this way
/// is [`io::ErrorKind::InvalidData`].
pub(crate) fn read_plain(path: &Path, most_bytes: u64) -> io::Result<String> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = match open(path, flags, Mode::empty()) {
        Err(Errno::LOOP | Errno::NXIO) => return Err(io::ErrorKind::InvalidData.into()),
        file => File::from(file?),
    };
    let status = file.metadata()?;
    if !status.is_file() || status.len() > most_bytes {
        return Err(io::ErrorKind::InvalidData.into());
    }

    let mut text = String::new();
    file.take(most_bytes).read_to_string(&mut text)?;
    Ok(text)
}
