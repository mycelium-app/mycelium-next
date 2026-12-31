//! What this machine can enforce, tried with a chat that does nothing.

use std::{
    env, fs, io,
    path::Path,
    process::{Command, Stdio},
};

use serde::Serialize;
use serde_json::{Value, json};

use crate::{namespace::NOT_IN_PLACE, sockets::can_be_supervised};

const NO_LIMITS: &str = "This machine cannot limit the memory and processes of a chat, so a chat can use all of the machine's memory and processes. Start Mycelium Runtime as a systemd user service to have the limits.";
const NO_NAMESPACES: &str = "This machine does not let bubblewrap make namespaces, so a chat can see which other programs run, and change the times and permissions of your files that it can only read. Allow user namespaces for bubblewrap to prevent that.";
const NO_BUBBLEWRAP: &str = "bubblewrap is missing, so a chat can see which other programs run, and change the times and permissions of your files that it can only read. Install bubblewrap to prevent that.";
const WEAKER_CONNECTIONS: &str = "This machine cannot check every connection of a chat in full, so a chat could reach other machines on the ports that are open to it, and gets no Unix sockets, which a local Postgres needs. Linux 6.7 or later can, unless kernel.yama.ptrace_scope is above 1.";

/// `None` where it works, or a sentence for the person.
#[derive(Debug, Serialize)]
pub struct Refused {
    namespaces: Option<&'static str>,
    limits: Option<&'static str>,
    connections: Option<&'static str>,
}

pub fn check(nono: &Path, bubblewrap: Option<&Path>) -> io::Result<Refused> {
    let namespaces = match bubblewrap {
        Some(program) => {
            let starts = allows(nono, Some(program), None)?;
            (!starts).then_some(NO_NAMESPACES)
        }
        None => Some(NO_BUBBLEWRAP),
    };
    let limits = allows(nono, None, Some((64, 64)))?;

    Ok(Refused {
        namespaces,
        limits: (!limits).then_some(NO_LIMITS),
        connections: (!can_be_supervised()).then_some(WEAKER_CONNECTIONS),
    })
}

/// A machine that is short of memory or processes for a moment has refused nothing. So a
/// refusal is a start that fails twice, while one that asks for nothing works.
fn allows(nono: &Path, bubblewrap: Option<&Path>, limits: Option<(u64, u32)>) -> io::Result<bool> {
    if starts_a_chat(nono, bubblewrap, limits)? {
        return Ok(true);
    }

    if !starts_a_chat(nono, None, None)? {
        return Err(io::Error::other("no chat starts on this machine now"));
    }

    starts_a_chat(nono, bubblewrap, limits)
}

fn starts_a_chat(
    nono: &Path,
    bubblewrap: Option<&Path>,
    limits: Option<(u64, u32)>,
) -> io::Result<bool> {
    let place = tempfile::tempdir()?;
    let root = place.path().canonicalize()?;
    let folder = root.join("chat");
    fs::create_dir(&folder)?;
    let settings = root.join("settings.json");
    let told = json!({
        "nono": nono,
        "bubblewrap": bubblewrap,
        "folder": folder,
        "private_folder": root.join("box"),
        "hidden_folders": [],
        "approvals": root.join("approvals"),
        "harness": {},
        "policy": nothing_allowed(limits),
    });
    fs::write(&settings, told.to_string())?;
    let this_program = env::current_exe()?;
    let status = Command::new(&this_program)
        .arg("run")
        .arg(settings)
        .arg("--")
        .arg(&this_program)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()?;
    if status.code() == Some(NOT_IN_PLACE) {
        return Err(io::Error::other("a chat took too long to start"));
    }

    Ok(status.success())
}

fn nothing_allowed(limits: Option<(u64, u32)>) -> Value {
    json!({
        "web_search": false,
        "internet": "off",
        "sites": {},
        "other_sites": "deny",
        "local_network": false,
        "files": "folder_only",
        "change_files": false,
        "extra_folders": {},
        "open_ports": false,
        "containers": false,
        "graphics_card": false,
        "environment": "basic",
        "memory_megabytes": limits.map(|(megabytes, _)| megabytes),
        "processes": limits.map(|(_, processes)| processes),
        "commands": {},
    })
}
