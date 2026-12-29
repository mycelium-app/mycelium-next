//! Keeps one window of the app: a second start hands its arguments to the first.

use std::{
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::DirBuilderExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    thread,
    time::Duration,
};

use tokio::sync::mpsc;

/// Longer than any arguments of this app.
const MOST_READ: u64 = 64 * 1024;
const READ_WITHIN: Duration = Duration::from_secs(1);

/// Stays the only one for as long as it exists.
pub struct Instance {
    /// The arguments of each later start.
    pub started: mpsc::UnboundedReceiver<Vec<String>>,
    _lock: File,
}

/// `None` if the app is open already. It has then been given these arguments.
/// `folder` is for this user only.
pub fn open(folder: &Path, arguments: &[String]) -> io::Result<Option<Instance>> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let socket = folder.join("settings.sock");
    let lock = File::create(folder.join("settings.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            let mut stream = UnixStream::connect(socket)?;
            stream.write_all(&serde_json::to_vec(arguments)?)?;
            stream.shutdown(Shutdown::Write)?;
            return Ok(None);
        }
        Err(fs::TryLockError::Error(error)) => return Err(error),
    }

    if let Err(error) = fs::remove_file(&socket)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }

    let listener = UnixListener::bind(socket)?;
    let (start, started) = mpsc::unbounded_channel();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            match read(&stream) {
                Ok(arguments) => {
                    if start.send(arguments).is_err() {
                        return;
                    }
                }
                Err(error) => log::warn!("a second start of the app was not understood: {error}"),
            }
        }
    });
    Ok(Some(Instance {
        started,
        _lock: lock,
    }))
}

fn read(stream: &UnixStream) -> io::Result<Vec<String>> {
    stream.set_read_timeout(Some(READ_WITHIN))?;
    let mut text = Vec::new();
    stream.take(MOST_READ).read_to_end(&mut text)?;
    Ok(serde_json::from_slice(&text)?)
}
