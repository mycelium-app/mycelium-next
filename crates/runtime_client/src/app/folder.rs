//! The files in a chat's folder, for the server of an app, which runs outside the
//! sandbox.
//!
//! An agent can put links into the folder, also while a file is being opened. So the
//! way to a file is worked out first and checked, and then walked without following
//! any link. All of it blocks, so call it from a blocking task.

use std::{
    ffi::OsStr,
    fs::File,
    io,
    os::{fd::OwnedFd, unix::ffi::OsStrExt},
    path::{Component, Path, PathBuf},
};

use runtime_protocol::id::Timestamp;
use rustix::{
    fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, statat},
    io::Errno,
};

#[derive(Debug, thiserror::Error)]
pub enum FolderError {
    #[error("this is outside the chat's folder")]
    Outside,
    #[error("it is not a file")]
    NotAFile,
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<Errno> for FolderError {
    fn from(error: Errno) -> Self {
        Self::Io(error.into())
    }
}

/// A file or folder that was inside a chat's folder when it was looked up.
#[derive(Clone, Debug)]
pub struct Place {
    root: PathBuf,
    /// Below `root`, without links.
    path: PathBuf,
}

/// Something in a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    /// Also for a link to a folder that is inside the chat's folder.
    pub is_folder: bool,
    pub changed_at: Option<Timestamp>,
}

impl Place {
    /// Follows links, and refuses what they lead to outside `folder`. `path` is
    /// relative to it, without `..`, and empty for the folder itself.
    pub fn find(folder: &Path, path: impl AsRef<Path>) -> Result<Self, FolderError> {
        let path = path.as_ref();
        let is_plain = path
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        if !is_plain {
            return Err(FolderError::Outside);
        }

        let root = folder.canonicalize()?;
        let real = root.join(path).canonicalize()?;
        let below = real.strip_prefix(&root);
        let path = below.map_err(|_| FolderError::Outside)?.to_owned();
        Ok(Self { root, path })
    }

    /// The whole path. An agent can put something else there at any time, so do not
    /// open it.
    pub fn whole_path(&self) -> PathBuf {
        self.root.join(&self.path)
    }

    /// Opens a file for reading, with its size. Fails if any part of the way has
    /// become a link.
    pub fn open(&self) -> Result<(File, u64), FolderError> {
        let file = File::from(self.walk(OFlags::NONBLOCK)?);
        let about = file.metadata()?;
        if !about.is_file() {
            return Err(FolderError::NotAFile);
        }

        Ok((file, about.len()))
    }

    /// At most `most` entries of a folder, folders first and then by name. Fails if
    /// any part of the way has become a link.
    pub fn list(&self, most: usize) -> Result<Vec<Found>, FolderError> {
        let opened = self.walk(OFlags::DIRECTORY)?;
        let mut all = Vec::new();
        for entry in Dir::read_from(&opened)? {
            if all.len() == most {
                break;
            }

            let entry = entry?;
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            if name == "." || name == ".." {
                continue;
            }

            let Ok(about) = statat(&opened, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW) else {
                continue;
            };
            let is_folder = match FileType::from_raw_mode(about.st_mode) {
                FileType::Directory => true,
                FileType::Symlink => self.leads_to_a_folder(name),
                _ => false,
            };
            let seconds = u64::try_from(about.st_mtime).ok();
            all.push(Found {
                name: name.to_string_lossy().into_owned(),
                is_folder,
                changed_at: seconds.map(|seconds| Timestamp(seconds * 1_000)),
            });
        }

        all.sort_by_key(|found| (!found.is_folder, found.name.to_lowercase()));
        Ok(all)
    }

    fn leads_to_a_folder(&self, link: &OsStr) -> bool {
        let target = Self::find(&self.root, self.path.join(link));
        target.is_ok_and(|target| target.walk(OFlags::DIRECTORY).is_ok())
    }

    fn walk(&self, how: OFlags) -> Result<OwnedFd, Errno> {
        let always = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let mut opened = open(&self.root, always | OFlags::DIRECTORY, Mode::empty())?;
        let mut parts = self.path.components().peekable();
        while let Some(part) = parts.next() {
            let is_last = parts.peek().is_none();
            let how = if is_last { how } else { OFlags::DIRECTORY };
            opened = openat(&opened, part.as_os_str(), always | how, Mode::empty())?;
        }

        Ok(opened)
    }
}
