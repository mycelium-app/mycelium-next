use std::{
    fs::{self, Permissions},
    io::{self, ErrorKind},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result};
use tokio::{net::UnixListener, task::JoinSet, time::sleep};

use crate::{
    chats::Chats,
    connection::{self, Client},
    network::Network,
};

const PAUSE_AFTER_FAILED_ACCEPT: Duration = Duration::from_millis(100);

/// Where clients connect. The file is removed when this is dropped.
pub struct Socket {
    listener: UnixListener,
    path: PathBuf,
}

impl Socket {
    /// The caller holds the lock on the folder, so a file already at `path`
    /// was left by a server that is gone.
    pub fn bind(path: PathBuf) -> Result<Self> {
        if let Err(error) = fs::remove_file(&path)
            && error.kind() != ErrorKind::NotFound
        {
            return Err(error).with_context(|| format!("Could not replace {}", path.display()));
        }

        let listener = UnixListener::bind(&path)
            .with_context(|| format!("Could not listen on {}", path.display()))?;
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        Ok(Self { listener, path })
    }

    /// Serves clients until dropped, which closes every connection.
    pub async fn serve(&self, chats: Chats, network: Network) {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                stream = accept(|| self.listener.accept()) => {
                    let (read, write) = stream.into_split();
                    let (chats, network) = (chats.clone(), network.clone());
                    let served = connection::serve(read, write, Client::Window, chats, network);
                    connections.spawn(served);
                }
                Some(_) = connections.join_next() => {}
            }
        }
    }
}

/// The next connection. Goes on after a failure, such as too many open files.
pub async fn accept<S, A, F>(attempt: impl Fn() -> F) -> S
where
    F: Future<Output = io::Result<(S, A)>>,
{
    loop {
        match attempt().await {
            Ok((stream, _)) => return stream,
            Err(error) => {
                eprintln!("Could not accept a connection: {error}");
                sleep(PAUSE_AFTER_FAILED_ACCEPT).await;
            }
        }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
