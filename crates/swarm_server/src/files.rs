//! The files of an agent's chat, for a person to look at.

use std::{io::Read, path::Path};

use runtime_client::app::folder::{FolderError, Place};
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
        let found = Place::find(&root, folder)?.list(MOST_FILES)?;
        let files = found.into_iter().map(|found| File {
            name: found.name,
            is_folder: found.is_folder,
        });
        Ok(files.collect())
    })
    .await
}

/// `None` if the file is not text, or too long to show.
pub async fn read(root: &Path, path: &str) -> Result<Option<String>, String> {
    let (root, path) = (root.to_owned(), path.to_owned());
    in_background(move || {
        let (file, size) = match Place::find(&root, path)?.open() {
            Err(FolderError::NotAFile) => return Ok(None),
            opened => opened?,
        };
        if size > LONGEST_TEXT {
            return Ok(None);
        }

        let mut bytes = Vec::new();
        file.take(LONGEST_TEXT).read_to_end(&mut bytes)?;
        Ok(String::from_utf8(bytes).ok())
    })
    .await
}

async fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, FolderError> + Send + 'static,
) -> Result<T, String> {
    let done = spawn_blocking(work).await.map_err(|_| NOT_THERE)?;
    done.map_err(|error| {
        let is_outside = matches!(error, FolderError::Outside);
        if is_outside { OUTSIDE } else { NOT_THERE }.to_owned()
    })
}
