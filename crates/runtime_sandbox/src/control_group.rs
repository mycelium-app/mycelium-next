//! `nono` names the control group that limits an agent after its own process ID, and
//! ends those whose process it cannot see. In a namespace every `nono` has the same ID
//! and sees no other, so each chat there gets a folder of its own to make it in.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use rustix::process::getuid;

const ALL: &str = "/sys/fs/cgroup";
const PREFIX: &str = "runtime-chat.";

/// Removed when dropped.
pub struct ControlGroup {
    pub folder: PathBuf,
    /// Where `nono` makes its own.
    pub place: PathBuf,
}

impl ControlGroup {
    /// `None` outside a systemd user session, where `nono` says that it has no limits.
    pub fn new() -> io::Result<Option<Self>> {
        let Some(place) = place_of_the_session()? else {
            return Ok(None);
        };
        remove_left_behind(&place)?;
        let folder = place.join(format!("{PREFIX}{}", std::process::id()));
        // An earlier process can have had the same ID.
        remove(&folder);
        fs::create_dir(&folder)?;
        let group = Self { folder, place };
        let available = fs::read_to_string(group.folder.join("cgroup.controllers"))?;
        for limit in ["memory", "pids"] {
            if available.split_whitespace().any(|name| name == limit) {
                let controls = group.folder.join("cgroup.subtree_control");
                fs::write(controls, format!("+{limit}"))?;
            }
        }

        Ok(Some(group))
    }
}

impl Drop for ControlGroup {
    fn drop(&mut self) {
        remove(&self.folder);
    }
}

fn place_of_the_session() -> io::Result<Option<PathBuf>> {
    let own = fs::read_to_string("/proc/self/cgroup")?;
    let own = own.lines().find_map(|line| line.strip_prefix("0::/"));
    let session = format!("user@{}.service", getuid().as_raw());
    let place = own.and_then(|own| {
        let place = Path::new(own).ancestors();
        place.filter(|place| place.ends_with(&session)).last()
    });

    Ok(place.map(|place| Path::new(ALL).join(place)))
}

/// A chat that was killed could not remove its own.
fn remove_left_behind(place: &Path) -> io::Result<()> {
    for entry in fs::read_dir(place)? {
        let entry = entry?;
        let name = entry.file_name();
        let process = name.to_str().and_then(|name| name.strip_prefix(PREFIX));
        if process.is_some_and(|process| !Path::new("/proc").join(process).exists()) {
            remove(&entry.path());
        }
    }

    Ok(())
}

/// The machine refuses this for one that still has a process.
fn remove(folder: &Path) {
    let inside = fs::read_dir(folder).into_iter().flatten().flatten();
    for entry in inside.filter(|entry| entry.path().is_dir()) {
        let _ = fs::remove_dir(entry.path());
    }

    let _ = fs::remove_dir(folder);
}
