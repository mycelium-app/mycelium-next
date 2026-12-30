//! The program `connect` that an app finds in the folder of Memories.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::Path,
    process,
};

use runtime_protocol::client::RUNTIME_FOLDER_VARIABLE;

const NAME: &str = "connect";
/// Only its owner may read or run it.
const MODE: u32 = 0o700;

/// Writes `folder/connect`, which runs `program connect` for the Runtime whose
/// sockets are in `runtime_folder`. It takes the place of an old one all at once.
pub fn write(folder: &Path, program: &Path, runtime_folder: &Path) -> io::Result<()> {
    let mut script = format!("#!/bin/sh\n{RUNTIME_FOLDER_VARIABLE}=").into_bytes();
    script.extend(quoted(runtime_folder));
    script.extend(b" exec ");
    script.extend(quoted(program));
    script.extend(b" connect\n");
    let unfinished = folder.join(format!("{NAME}.{}", process::id()));
    let _ = fs::remove_file(&unfinished);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(MODE)
        .open(&unfinished)?;
    file.write_all(&script)?;
    drop(file);
    fs::rename(unfinished, folder.join(NAME))
}

/// As one word of a shell.
fn quoted(path: &Path) -> Vec<u8> {
    let bytes = path.as_os_str().as_bytes();
    let parts: Vec<&[u8]> = bytes.split(|byte| *byte == b'\'').collect();
    let inside = parts.join(&br"'\''"[..]);
    [b"'".as_slice(), &inside, b"'"].concat()
}
