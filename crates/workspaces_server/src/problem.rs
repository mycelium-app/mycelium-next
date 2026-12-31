use std::io;

use runtime_client::app::{RequestError, folder::FolderError};
use runtime_protocol::command::ErrorReason;

use crate::git::GitError;

/// For a person or an agent to read.
#[derive(Debug, thiserror::Error)]
pub enum Problem {
    #[error("{0}")]
    Runtime(#[from] RequestError),
    #[error("{0}")]
    Git(#[from] GitError),
    #[error("This file cannot be read: {0}")]
    File(#[source] io::Error),
    #[error("The terminal could not start: {0}")]
    Terminal(String),
    #[error("This is outside the folder of the workspace")]
    Outside,
    #[error("This machine may not use the group of this workspace")]
    NotAllowed,
    #[error("This workspace has no folder on this machine")]
    NoFolder,
    #[error(
        "This workspace was started without a folder, so each one that you start gets a new folder \
         of its own. Leave out the folder"
    )]
    OnlyOwnFolders,
    #[error("This was removed in the meantime")]
    Gone,
    #[error("Somebody else keeps changing this. Try again")]
    Contested,
    #[error("A newer version saved this. Update this machine to change it")]
    Newer,
    #[error("{0}")]
    Other(String),
}

impl From<FolderError> for Problem {
    fn from(error: FolderError) -> Self {
        match error {
            FolderError::Outside => Self::Outside,
            FolderError::NotAFile => Self::File(io::Error::other(error)),
            FolderError::Io(error) => Self::File(error),
        }
    }
}

impl Problem {
    pub fn other(text: impl Into<String>) -> Self {
        Self::Other(text.into())
    }

    /// Somebody else was faster, and what is left to do has to be looked at again.
    pub fn is_race(&self) -> bool {
        matches!(self, Self::Gone | Self::Contested) || self.is_change()
    }

    /// Trying again would fail in the same way.
    pub fn is_final(&self) -> bool {
        match self {
            Self::Runtime(RequestError::Refused(error)) => matches!(
                error.reason,
                ErrorReason::NotAllowed
                    | ErrorReason::InvalidRequest
                    | ErrorReason::Conflict
                    | ErrorReason::ChatDeleted
                    | ErrorReason::ChatNotFound
                    | ErrorReason::TooLarge
            ),
            Self::Outside
            | Self::NoFolder
            | Self::OnlyOwnFolders
            | Self::File(_)
            | Self::Newer
            | Self::Other(_) => true,
            _ => false,
        }
    }

    /// The record was not what the write expected.
    pub fn is_change(&self) -> bool {
        self.is_refusal(ErrorReason::Changed)
    }

    pub fn is_refusal(&self, reason: ErrorReason) -> bool {
        matches!(self, Self::Runtime(RequestError::Refused(error)) if error.reason == reason)
    }
}
