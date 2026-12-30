use std::{fs::Permissions, os::unix::fs::PermissionsExt};

use tempfile::Builder;

/// Makes temporary folders that only this person can open, whatever the umask is.
pub(crate) fn private_folder() -> Builder<'static, 'static> {
    let mut folder = Builder::new();
    folder.permissions(Permissions::from_mode(0o700));
    folder
}
