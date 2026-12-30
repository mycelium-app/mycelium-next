use std::{
    env,
    fs::{self, DirBuilder, File, Permissions, TryLockError},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use clap::Args;
use runtime_protocol::client::{runtime_folder, socket_in};

const APP_FOLDER: &str = "mycelium-runtime";
const OWNER_ONLY: u32 = 0o700;
const SERVER_LOCK: &str = "server.lock";
const DATA_LOCK: &str = "data.lock";

#[derive(Args)]
pub struct FolderArguments {
    /// Where chats and settings are kept [default: $XDG_DATA_HOME/mycelium-runtime]
    #[arg(long, env = "MYCELIUM_RUNTIME_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// Where the sockets are [default: $MYCELIUM_RUNTIME_RUNTIME_DIR or $XDG_RUNTIME_DIR/mycelium-runtime]
    #[arg(long)]
    runtime_dir: Option<PathBuf>,
}

impl FolderArguments {
    /// Where a running server that was started with these arguments listens.
    pub fn socket(&self) -> Result<PathBuf> {
        Ok(socket_in(&self.runtime()?))
    }

    fn runtime(&self) -> Result<PathBuf> {
        match &self.runtime_dir {
            Some(folder) => Ok(std::path::absolute(folder)?),
            None => runtime_folder()
                .filter(|folder| folder.is_absolute())
                .context("Set XDG_RUNTIME_DIR, or choose a folder with --runtime-dir"),
        }
    }
}

/// The server's two folders. No other server can open them while this exists.
pub struct Folders {
    data: PathBuf,
    runtime: PathBuf,
    _locks: [File; 2],
}

impl Folders {
    pub fn open(arguments: FolderArguments) -> Result<Self> {
        let runtime = arguments.runtime()?;
        let data = match arguments.data_dir {
            Some(folder) => std::path::absolute(folder)?,
            None => default_data_folder()?,
        };
        for (folder, lock) in [(&runtime, SERVER_LOCK), (&data, DATA_LOCK)] {
            let is_closed = make_private(folder);
            if is_closed.is_ok() || folder.join(lock).is_file() {
                fs::set_permissions(folder, Permissions::from_mode(OWNER_ONLY))?;
            } else {
                is_closed?;
            }
        }

        let [data, runtime] = [fs::canonicalize(data)?, fs::canonicalize(runtime)?];
        let locks = [
            lock(&runtime.join(SERVER_LOCK))?,
            lock(&data.join(DATA_LOCK))?,
        ];

        Ok(Self {
            data,
            runtime,
            _locks: locks,
        })
    }

    pub fn data(&self) -> &Path {
        &self.data
    }

    pub fn runtime(&self) -> &Path {
        &self.runtime
    }

    pub fn socket(&self) -> PathBuf {
        socket_in(&self.runtime)
    }
}

fn default_data_folder() -> Result<PathBuf> {
    if let Some(data_home) = absolute_from_env("XDG_DATA_HOME") {
        return Ok(data_home.join(APP_FOLDER));
    }

    let home = env::home_dir().context("Set HOME, or choose a folder with --data-dir")?;
    Ok(home.join(".local/share").join(APP_FOLDER))
}

fn absolute_from_env(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

pub fn make_private(folder: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(OWNER_ONLY)
        .create(folder)
        .with_context(|| format!("Could not create {}", folder.display()))?;
    let mode = fs::metadata(folder)?.permissions().mode();
    if mode & 0o077 != 0 {
        bail!(
            "Other users can open {}. Run `chmod 700` on it, or choose another folder",
            folder.display()
        );
    }

    Ok(())
}

/// The same for a folder of this server that agents write in: a command there can have let
/// other users in, or shut everyone out.
pub fn make_private_again(folder: &Path) -> Result<()> {
    if folder.is_dir() {
        fs::set_permissions(folder, Permissions::from_mode(OWNER_ONLY))?;
    }

    make_private(folder)
}

fn lock(path: &Path) -> Result<File> {
    let file = File::create(path).with_context(|| format!("Could not open {}", path.display()))?;
    fs::set_permissions(path, Permissions::from_mode(0o600))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!(
            "Mycelium Runtime is already running, and uses {}",
            path.parent().unwrap_or(path).display()
        ),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("Could not lock {}", path.display()))
        }
    }
}
