//! Git stops if it may not read the person's settings. An agent that cannot open them
//! gets settings that only say who the person is, because the real ones can hold a
//! token.

use std::{
    env, fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::given;

const IDENTITY: [&str; 2] = ["name", "email"];

/// The person's own settings, where links are followed.
pub fn settings() -> impl Iterator<Item = PathBuf> {
    let at_home = env::var_os("HOME").into_iter().flat_map(|home| {
        let home = PathBuf::from(home);
        [home.join(".gitconfig"), home.join(".config/git/config")]
    });
    let chosen = env::var_os("XDG_CONFIG_HOME").filter(|folder| !folder.is_empty());
    let chosen = chosen.map(|folder| Path::new(&folder).join("git/config"));

    at_home
        .chain(chosen)
        .filter_map(|file| file.canonicalize().ok())
}

/// Makes no file if the person has neither a name nor an email address.
pub fn write_identity(git: Option<&Path>, to: &Path) -> io::Result<()> {
    match fs::remove_file(to) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }

    let line = |key: &&str| Some(format!("\t{key} = {}\n", quoted(&value(git?, key)?)));
    let identity: String = IDENTITY.iter().filter_map(line).collect();
    if identity.is_empty() {
        return Ok(());
    }

    fs::write(to, format!("[user]\n{identity}"))
}

/// Asked away from the chat's folder, whose settings the agent can change.
fn value(git: &Path, key: &str) -> Option<String> {
    let mut command = Command::new(git);
    given::keep_from(&mut command);
    for (name, _) in env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }

    let answer = command
        .args(["-c", "core.fsmonitor=false"])
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["config", "--null", "--get", &format!("user.{key}")])
        .current_dir("/")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|answer| answer.status.success())?;
    let value = String::from_utf8_lossy(&answer.stdout);

    Some(value.trim_end_matches('\0').to_owned())
}

fn quoted(value: &str) -> String {
    let value = value
        .replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('\n', r"\n");

    format!("\"{value}\"")
}
