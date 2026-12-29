//! The fields that say where a restic repository is and how to get in.

use gpui_kit::{component::input::InputState, *};
use runtime_protocol::{
    backup::{StorageKind, StorageLogin},
    mcp::Secret,
};

use crate::widgets::text_field;

/// What an error is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    ComputerName,
    Repository,
    LoginName,
    LoginSecret,
    EncryptionKey,
    Keep,
    /// All of it, such as a repository that cannot be reached.
    Whole,
}

pub type Problem = (Field, SharedString);

/// Where a repository is, as entered.
pub struct Entered {
    pub repository: String,
    pub login_name: Option<String>,
    /// `None` without a login, or if the secret that was saved for it stays.
    pub login_secret: Option<Secret>,
}

impl Entered {
    pub fn login(&self) -> Option<StorageLogin> {
        Some(StorageLogin {
            name: self.login_name.clone()?,
            secret: self.login_secret.clone()?,
        })
    }
}

/// What the login of a storage is called there.
struct LoginLabels {
    name: &'static str,
    secret: &'static str,
    enter_name: &'static str,
    enter_secret: &'static str,
}

pub struct StorageForm {
    pub repository: Entity<InputState>,
    pub login_name: Entity<InputState>,
    pub login_secret: Entity<InputState>,
    /// The repository and the name whose secret Runtime has.
    saved: Option<(String, String)>,
}

impl StorageForm {
    pub fn new(
        repository: String,
        login_name: Option<String>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let name = login_name.clone().unwrap_or_default();
        Self {
            repository: cx.new(|cx| InputState::new(window, cx).default_value(repository.clone())),
            login_name: cx.new(|cx| InputState::new(window, cx).default_value(name)),
            login_secret: cx.new(|cx| InputState::new(window, cx).masked(true)),
            saved: login_name.map(|name| (repository, name)),
        }
    }

    pub fn inputs(&self) -> [&Entity<InputState>; 3] {
        [&self.repository, &self.login_name, &self.login_secret]
    }

    /// Whether Runtime has the secret of the login that is entered.
    pub fn is_secret_saved(&self, cx: &App) -> bool {
        let entered = (typed(&self.repository, cx), typed(&self.login_name, cx));
        self.saved.as_ref() == Some(&entered)
    }

    pub fn read(&self, cx: &App) -> Result<Entered, Problem> {
        let repository = typed(&self.repository, cx);
        if repository.is_empty() {
            let error = "Enter the address of the repository, such as \
                s3:https://s3.example.com/runtime-backup";
            return Err((Field::Repository, error.into()));
        }

        let Some(kind) = StorageKind::of(&repository) else {
            let error = "Start the address with s3:, b2:, azure:, rest:, sftp:, rclone: or /";
            return Err((Field::Repository, error.into()));
        };
        let labels = login_labels(Some(kind));
        let name = typed(&self.login_name, cx);
        let secret = typed(&self.login_secret, cx);
        let is_without_login = !kind.needs_login() && name.is_empty() && secret.is_empty();
        if !kind.takes_login() || is_without_login {
            return Ok(Entered {
                repository,
                login_name: None,
                login_secret: None,
            });
        }

        if name.is_empty() {
            return Err((Field::LoginName, labels.enter_name.into()));
        }

        if secret.is_empty() && !self.is_secret_saved(cx) {
            return Err((Field::LoginSecret, labels.enter_secret.into()));
        }

        Ok(Entered {
            repository,
            login_name: Some(name),
            login_secret: (!secret.is_empty()).then(|| Secret::new(secret)),
        })
    }

    /// The login only shows for storage that takes one.
    pub fn fields(&self, problem: Option<&Problem>, cx: &App) -> Vec<Div> {
        let error = |of: Field| error_of(problem, of);
        let repository = text_field(
            "Restic repository",
            &self.repository,
            error(Field::Repository),
            cx,
        );
        let kind = StorageKind::of(&typed(&self.repository, cx));
        if kind.is_some_and(|kind| !kind.takes_login()) {
            return vec![repository];
        }

        let labels = login_labels(kind);
        let name = text_field(labels.name, &self.login_name, error(Field::LoginName), cx);
        let secret = text_field(
            labels.secret,
            &self.login_secret,
            error(Field::LoginSecret),
            cx,
        );
        let login = div()
            .flex()
            .gap_4()
            .child(name.flex_1().min_w_0())
            .child(secret.flex_1().min_w_0());
        vec![repository, login]
    }
}

pub fn typed(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_owned()
}

pub fn error_of(problem: Option<&Problem>, of: Field) -> Option<&SharedString> {
    let problem = problem.filter(|(field, _)| *field == of);
    problem.map(|(_, error)| error)
}

fn login_labels(kind: Option<StorageKind>) -> LoginLabels {
    match kind {
        Some(StorageKind::B2) => LoginLabels {
            name: "Key ID",
            secret: "Application key",
            enter_name: "Enter the key ID",
            enter_secret: "Enter the application key",
        },
        Some(StorageKind::Azure) => LoginLabels {
            name: "Account name",
            secret: "Account key",
            enter_name: "Enter the account name",
            enter_secret: "Enter the account key",
        },
        Some(StorageKind::Rest) => LoginLabels {
            name: "User name",
            secret: "Password",
            enter_name: "Enter the user name",
            enter_secret: "Enter the password",
        },
        _ => LoginLabels {
            name: "Access key ID",
            secret: "Secret access key",
            enter_name: "Enter the access key ID",
            enter_secret: "Enter the secret access key",
        },
    }
}
