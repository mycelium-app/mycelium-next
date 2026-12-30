//! Keeps one window of an app: a second start hands its arguments to the first.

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
    time::{Duration, Instant},
};

use tokio::sync::mpsc;

/// Longer than any arguments of an app.
const MOST_READ: u64 = 64 * 1024;
const READ_WITHIN: Duration = Duration::from_secs(1);
/// How long a start tries to reach an app that is starting or closing.
const HANDS_OVER_WITHIN: Duration = Duration::from_secs(2);
const TRIES_AGAIN_AFTER: Duration = Duration::from_millis(20);
/// Says that the window gets the arguments.
const TAKEN: u8 = 1;

/// Stays the only one of its app for as long as it exists.
pub struct Instance {
    /// The arguments of each later start.
    pub started: mpsc::UnboundedReceiver<Vec<String>>,
    /// `None` if the app opens beside any other one.
    _lock: Option<File>,
}

/// `None` if the app is open already. It has then taken these arguments.
/// `folder` is for this user only, and `name` tells one app from another. If
/// neither works, the app opens beside any other one.
pub fn open(folder: &Path, name: &str, arguments: &[String]) -> Option<Instance> {
    match only_one(folder, name, arguments) {
        Ok(instance) => instance,
        Err(error) => {
            log::warn!("this window opens beside any other one: {error}");
            let (_, started) = mpsc::unbounded_channel();
            Some(Instance {
                started,
                _lock: None,
            })
        }
    }
}

fn only_one(folder: &Path, name: &str, arguments: &[String]) -> io::Result<Option<Instance>> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let socket = folder.join(format!("{name}.sock"));
    let lock = File::create(folder.join(format!("{name}.lock")))?;
    let deadline = Instant::now() + HANDS_OVER_WITHIN;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }

        match hand_over(&socket, arguments) {
            Ok(()) => return Ok(None),
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => thread::sleep(TRIES_AGAIN_AFTER),
        }
    }

    if let Err(error) = fs::remove_file(&socket)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }

    let listener = UnixListener::bind(socket)?;
    let (start, started) = mpsc::unbounded_channel();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            match read(&stream) {
                Ok(arguments) => {
                    if start.send(arguments).is_err() {
                        return;
                    }

                    let _ = stream.write_all(&[TAKEN]);
                }
                Err(error) => log::warn!("a second start of the app was not understood: {error}"),
            }
        }
    });
    Ok(Some(Instance {
        started,
        _lock: Some(lock),
    }))
}

fn hand_over(socket: &Path, arguments: &[String]) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(READ_WITHIN))?;
    stream.write_all(&serde_json::to_vec(arguments)?)?;
    stream.shutdown(Shutdown::Write)?;
    stream.read_exact(&mut [0])
}

fn read(stream: &UnixStream) -> io::Result<Vec<String>> {
    stream.set_read_timeout(Some(READ_WITHIN))?;
    let mut text = Vec::new();
    stream.take(MOST_READ).read_to_end(&mut text)?;
    Ok(serde_json::from_slice(&text)?)
}
