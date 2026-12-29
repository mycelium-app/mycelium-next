use std::io;

/// Each says what went wrong and how to fix it, for a person to read.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("restic was not found. Install it on this machine, then try again")]
    ResticMissing,
    #[error("{0}")]
    BadAddress(&'static str),
    #[error("The storage could not be reached. Check the address and the connection: {0}")]
    Unreachable(String),
    #[error("The storage refused the login. Check it and try again: {0}")]
    LoginRefused(String),
    #[error("There is no backup at this address. Check the repository")]
    NoRepository,
    #[error("This encryption key does not open the repository. Enter the key it was made with")]
    WrongKey,
    #[error("Another machine is using the repository. It is tried again later")]
    Busy,
    #[error("There is no space left: {0}")]
    Full(String),
    #[error("restic could not finish: {0}")]
    Failed(String),
    #[error("restic said something that this version of Mycelium Runtime does not understand: {0}")]
    NotUnderstood(#[from] serde_json::Error),
    #[error("restic could not be run: {0}")]
    Io(#[from] io::Error),
}

impl Error {
    /// The same in a few words.
    pub fn summary(&self) -> &'static str {
        match self {
            Self::ResticMissing => "restic is not installed",
            Self::BadAddress(_) => "The address can't be used",
            Self::Unreachable(_) => "Couldn't reach storage",
            Self::LoginRefused(_) => "Storage refused the login",
            Self::NoRepository => "The repository is gone",
            Self::WrongKey => "Wrong encryption key",
            Self::Busy => "The repository is in use",
            Self::Full(_) => "No space left",
            Self::Failed(_) | Self::NotUnderstood(_) | Self::Io(_) => "Couldn't back up",
        }
    }

    /// What restic's last words mean.
    pub(crate) fn said(code: Option<i32>, message: &str) -> Self {
        match code {
            Some(10) => return Self::NoRepository,
            Some(11) => return Self::Busy,
            Some(12) => return Self::WrongKey,
            _ => {}
        }

        let lower = message.to_lowercase();
        let says = |any: &[&str]| any.iter().any(|words| lower.contains(words));
        let has_code = |any: &[&str]| {
            let mut words = lower.split(|letter: char| !letter.is_alphanumeric());
            words.any(|word| any.contains(&word))
        };
        let message = message.to_owned();
        if says(&["no space left", "quota exceeded", "disk full"]) {
            Self::Full(message)
        } else if says(&[
            "access denied",
            "accessdenied",
            "access key id",
            "signature",
            "unauthorized",
            "forbidden",
            "permission denied (",
        ]) || has_code(&["401", "403"])
        {
            Self::LoginRefused(message)
        } else if says(&[
            "dial tcp",
            "connection refused",
            "connection reset",
            "no such host",
            "timeout",
            "timed out",
            "unreachable",
            "unable to start the sftp session",
        ]) {
            Self::Unreachable(message)
        } else {
            Self::Failed(message)
        }
    }
}
