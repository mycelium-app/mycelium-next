use std::{ffi::OsString, fs, io, path::PathBuf, process::Stdio, time::Duration};

use tokio::{
    process::Command,
    time::{sleep, timeout},
};

use crate::{
    ARBITER, Error, Result,
    place::{self, Place},
    remove,
};

const STARTS_WITHIN: Duration = Duration::from_secs(60);
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// The helper that [`crate::Installation::switch`] starts: a program of the old
/// version, called with what follows [`crate::FINISH_UPDATE`]. Restarts the
/// service with the new version, and goes back if that one does not say in time
/// that it started.
pub async fn finish(arguments: impl IntoIterator<Item = OsString>) -> Result<()> {
    let arguments: Vec<_> = arguments.into_iter().collect();
    let [root, rest @ ..] = arguments.as_slice() else {
        return Err(Error::Arguments);
    };
    let rest: Option<Vec<_>> = rest.iter().map(|argument| argument.to_str()).collect();
    let Some([program, old, new]) = rest.as_deref() else {
        return Err(Error::Arguments);
    };
    let place = Place {
        root: PathBuf::from(root),
        version: (*old).to_owned(),
        program: (*program).to_owned(),
    };

    if let Err(error) = start(&place, new).await {
        eprintln!("The update to {new} failed, so {old} starts again: {error}");
        let went_back = place.set_current(old);
        let restarted = restart(&place.program).await;
        place.save_failure(new, &error)?;
        return went_back.and(restarted);
    }

    place.save_success(new)?;
    remove_unused(&place, new).await
}

async fn start(place: &Place, version: &str) -> Result<()> {
    place.forget_started()?;
    place.set_current(version)?;
    restart(&place.program).await?;
    let started = async {
        while place.started().as_deref() != Some(version) {
            sleep(LOOK_EVERY).await;
        }
    };
    let started = timeout(STARTS_WITHIN, started).await;
    started.map_err(|_| Error::DidNotStart {
        version: version.to_owned(),
        seconds: STARTS_WITHIN.as_secs(),
    })
}

/// Does not wait for the service. One that failed too often has to be reset
/// before it can start again.
async fn restart(program: &str) -> Result<()> {
    let service = match program {
        ARBITER => "mycelium-arbiter.service",
        _ => "mycelium-runtime.service",
    };
    let _ = systemctl("reset-failed", service).await;
    systemctl("restart", service).await.map_err(Error::Restart)
}

async fn systemctl(action: &str, service: &str) -> io::Result<()> {
    let output = Command::new("timeout")
        .args(["30", "systemctl", "--user", "--no-block", action, service])
        .stdin(Stdio::null())
        .output()
        .await?;
    if !output.status.success() {
        let errors = String::from_utf8_lossy(&output.stderr);
        let reason = match errors.trim() {
            "" => "systemctl does not answer",
            errors => errors,
        };
        return Err(io::Error::other(reason.to_owned()));
    }

    Ok(())
}

/// Keeps the new version, the one before it, and those that a process still uses.
async fn remove_unused(place: &Place, new: &str) -> Result<()> {
    for folder in fs::read_dir(place.versions())? {
        let folder = folder?;
        let name = folder.file_name();
        if name != *new && name != *place.version && !place::is_in_use(&folder.path())? {
            remove(&folder.path()).await?;
        }
    }

    Ok(())
}
