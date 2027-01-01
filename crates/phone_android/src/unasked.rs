//! Whether the person still has to be asked for notifications. An app can get its login from the
//! other one before it has a window to ask in.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::standing::Login;

pub struct Unasked {
    file: PathBuf,
}

impl Unasked {
    pub fn open(folder: &Path) -> Self {
        Self {
            file: folder.join("unasked"),
        }
    }

    /// Call it before `after` is kept.
    pub fn follow(&self, before: &Login, after: &Login) -> io::Result<()> {
        if before.machine().is_none() && after.machine().is_some() {
            fs::write(&self.file, [])?;
        }

        Ok(())
    }

    /// An app that had its login before there was this question is not asked.
    pub fn is_due(&self) -> bool {
        self.file.exists()
    }

    pub fn answered(&self) -> io::Result<()> {
        match fs::remove_file(&self.file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            removed => removed,
        }
    }
}

#[cfg(test)]
mod tests {
    use runtime_protocol::id::MachineId;

    use super::*;

    const NO_LOGIN: Login = Login::None { left: None };

    fn copied(term: u64) -> Login {
        Login::Copied {
            machine: MachineId::new("phone-id"),
            term,
        }
    }

    #[test]
    fn a_new_login_asks_until_the_person_answers_also_after_a_restart() {
        let folder = tempfile::tempdir().unwrap();
        let unasked = Unasked::open(folder.path());
        unasked.follow(&NO_LOGIN, &copied(1)).unwrap();
        assert!(Unasked::open(folder.path()).is_due());

        unasked.answered().unwrap();
        assert!(!Unasked::open(folder.path()).is_due());
    }

    #[test]
    fn an_app_that_keeps_its_login_does_not_ask() {
        let folder = tempfile::tempdir().unwrap();
        let unasked = Unasked::open(folder.path());
        unasked.follow(&copied(1), &copied(2)).unwrap();
        assert!(!unasked.is_due());

        unasked.answered().unwrap();
    }

    #[test]
    fn a_phone_that_joins_again_after_a_removal_asks_again() {
        let folder = tempfile::tempdir().unwrap();
        let unasked = Unasked::open(folder.path());
        let left = Some(MachineId::new("phone-id"));
        unasked
            .follow(&copied(1), &Login::None { left: left.clone() })
            .unwrap();
        assert!(!unasked.is_due());

        unasked.follow(&Login::None { left }, &copied(2)).unwrap();
        assert!(unasked.is_due());
    }
}
