//! What this machine can enforce, tried with a chat that does nothing.

use std::{
    env, fs, io,
    path::Path,
    process::{Command, Stdio},
};

use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    namespace::NOT_IN_PLACE,
    sockets::{can_be_supervised, kernel_limits_ports, may_look_into_children},
};

const NO_LIMITS: &str = "This machine cannot limit the memory and processes of a chat, so a chat can use all of the machine's memory and processes. Start Mycelium Runtime as a systemd user service to have the limits.";
const NO_NAMESPACES: &str = "This machine does not let bubblewrap make namespaces, so a chat can see which other programs run, and change the times and permissions of your files that it can only read. Allow user namespaces for bubblewrap to prevent that.";
const NO_BUBBLEWRAP: &str = "bubblewrap is missing, so a chat can see which other programs run, and change the times and permissions of your files that it can only read. Install bubblewrap to prevent that.";
const WEAKER_CONNECTIONS: &str = "This machine cannot check every connection of a chat in full, so a chat could reach other machines on the ports that are open to it, and gets no Unix sockets, which a local Postgres needs.";

/// `None` where it works, or a sentence for the person.
#[derive(Debug, Serialize)]
pub struct Refused {
    namespaces: Option<&'static str>,
    limits: Option<&'static str>,
    connections: Option<String>,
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
        connections: match (can_be_supervised(), kernel_limits_ports()) {
            (true, _) => None,
            (false, true) if may_look_into_children() => Some(WEAKER_CONNECTIONS.to_owned()),
            (false, true) => Some(format!(
                "{WEAKER_CONNECTIONS} Set kernel.yama.ptrace_scope to 1 to change that."
            )),
            (false, false) => Some(no_connections(false, may_look_into_children())),
        },
    })
}

/// Why a chat whose policy limits sites or ports does not start, and what helps.
pub fn no_connections(has_card: bool, may_look_into_children: bool) -> String {
    let help = if has_card {
        "Close the graphics card in the chat's policy, or install"
    } else if may_look_into_children {
        "Install"
    } else {
        "Set kernel.yama.ptrace_scope to 1, or install"
    };

    format!(
        "This machine cannot keep a chat to the sites and ports that its rules allow, so chats with such rules do not start. {help} Linux 6.7 or later. On Ubuntu 22.04, run sudo apt install linux-generic-hwe-22.04 and restart the machine."
    )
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

#[cfg(test)]
mod tests {
    use super::no_connections;

    #[test]
    fn only_a_step_that_helps_is_named() {
        let told = [(true, true), (false, false), (false, true)]
            .map(|(has_card, may_look)| no_connections(has_card, may_look));

        assert_eq!(
            told.each_ref().map(|it| it.contains("graphics card")),
            [true, false, false]
        );
        assert_eq!(
            told.each_ref().map(|it| it.contains("ptrace_scope")),
            [false, true, false]
        );
        assert!(told.iter().all(|it| it.contains("linux-generic-hwe-22.04")));
    }
}
