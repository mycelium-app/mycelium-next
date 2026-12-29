use runtime_protocol::backup::{Storage, StorageKind};

use crate::error::Error;

/// Refuses an address that Runtime does not pass to restic.
pub fn check_address(repository: &str) -> Result<StorageKind, Error> {
    let kind = StorageKind::of(repository).ok_or(Error::BadAddress(
        "Enter the address as restic writes it, such as s3:https://s3.example.com/bucket, sftp:user@example.com:/folder or /folder",
    ))?;
    if repository.chars().any(char::is_control) {
        return Err(Error::BadAddress("The address must be on one line"));
    }

    let server = repository.split_once("://").map(|(_, rest)| rest);
    let server = server.and_then(|rest| rest.split('/').next());
    let login = server.and_then(|server| server.rsplit_once('@'));
    if kind != StorageKind::Sftp && login.is_some() {
        return Err(Error::BadAddress(
            "Take the login out of the address, and enter it in its own fields",
        ));
    }

    let host = repository
        .trim_start_matches("sftp:")
        .trim_start_matches('/');
    if kind == StorageKind::Sftp && host.starts_with('-') {
        return Err(Error::BadAddress(
            "A server's name can't start with a hyphen",
        ));
    }

    if let Some(remote) = repository.strip_prefix("rclone:")
        && !is_remote(remote)
    {
        return Err(Error::BadAddress(
            "Enter the name of a remote that rclone has on each control plane node, such as rclone:storage:folder",
        ));
    }

    Ok(kind)
}

/// Whether it starts with the name of a remote. Anything else could be an option of
/// rclone, or settings that name a program to run.
fn is_remote(address: &str) -> bool {
    let Some((name, _)) = address.split_once(':') else {
        return false;
    };
    let is_allowed = |letter: char| letter.is_alphanumeric() || "_-.+@ ".contains(letter);
    !name.is_empty() && !name.starts_with(['-', ' ']) && name.chars().all(is_allowed)
}

/// The environment variables that tell restic how to sign in.
pub fn login_variables(storage: &Storage) -> Result<Vec<(&'static str, String)>, Error> {
    let kind = check_address(&storage.repository)?;
    let names = match kind {
        StorageKind::S3 => ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"],
        StorageKind::B2 => ["B2_ACCOUNT_ID", "B2_ACCOUNT_KEY"],
        StorageKind::Azure => ["AZURE_ACCOUNT_NAME", "AZURE_ACCOUNT_KEY"],
        StorageKind::Rest => ["RESTIC_REST_USERNAME", "RESTIC_REST_PASSWORD"],
        StorageKind::Sftp | StorageKind::Rclone | StorageKind::Folder => return Ok(Vec::new()),
    };
    match &storage.login {
        Some(login) => {
            let values = [login.name.clone(), login.secret.expose().to_owned()];
            Ok(names.into_iter().zip(values).collect())
        }
        None if kind.needs_login() => {
            Err(Error::BadAddress("This storage needs a login. Enter it"))
        }
        None => Ok(Vec::new()),
    }
}
