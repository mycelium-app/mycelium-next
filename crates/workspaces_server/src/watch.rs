//! Notices changes in the folder of the chat that a window shows.

use std::{
    collections::hash_map::DefaultHasher,
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    time::Duration,
};

use runtime_protocol::{app::ChannelId, id::ChatId};
use workspaces_protocol::message::ToWindow;

use crate::{files::changed_at, server::Server};

const PAUSE: Duration = Duration::from_secs(3);
const MOST_FILES: usize = 5_000;

impl Server {
    /// Tells the window each time. Never ends.
    pub async fn watch(self, channel: ChannelId, chat: ChatId, folder: PathBuf) {
        let mut before = None;
        loop {
            let now = self.look_of(chat, &folder).await;
            let has_changed = before.is_some_and(|before| before != now);
            if has_changed {
                self.send(channel, &ToWindow::FolderChanged { chat });
            }

            before = Some(now);
            tokio::time::sleep(PAUSE).await;
        }
    }

    /// Differs once something in the folder has changed.
    async fn look_of(&self, chat: ChatId, folder: &Path) -> u64 {
        let mut look = DefaultHasher::new();
        if let Ok(repository) = self.git(chat).look().await {
            for path in repository.changed_files.iter().take(MOST_FILES) {
                changed_at(&folder.join(path)).hash(&mut look);
            }

            repository.state.hash(&mut look);
            return look.finish();
        }

        let folder = folder.to_owned();
        let files = tokio::task::spawn_blocking(move || times_in(&folder)).await;
        files.unwrap_or_default().hash(&mut look);
        look.finish()
    }
}

fn times_in(folder: &Path) -> Vec<(PathBuf, Option<u128>)> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            if found.len() >= MOST_FILES {
                return found;
            }

            let path = entry.path();
            let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if is_folder {
                folders.push(path.clone());
            }

            found.push((path.clone(), changed_at(&path)));
        }
    }

    found
}
