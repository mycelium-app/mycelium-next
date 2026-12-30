//! The program that a connected app starts.

#![allow(clippy::unwrap_used)]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

use memory_server::script;

/// Prints what it was started with.
fn stand_in(path: &Path) {
    let program = "#!/bin/sh\nprintf '%s\\n' \"$@\" \"$MYCELIUM_RUNTIME_RUNTIME_DIR\"\n";
    fs::write(path, program).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn connect_starts_the_program_for_its_runtime_and_takes_the_place_of_an_old_one() {
    let temporary = tempfile::tempdir().unwrap();
    let folder = temporary.path().join("Ada's data");
    fs::create_dir(&folder).unwrap();
    let program = folder.join("it's the server");
    stand_in(&program);
    let runtime_folder = temporary.path().join("Runtime's folder");
    let written = folder.join("connect");
    fs::write(&written, "old").unwrap();

    script::write(&folder, &program, &runtime_folder).unwrap();

    let mode = fs::metadata(&written).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    let output = Command::new(&written).output().unwrap();
    let printed = String::from_utf8(output.stdout).unwrap();
    let expected = format!("connect\n{}\n", runtime_folder.display());
    assert_eq!(printed, expected);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
}
