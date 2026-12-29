//! Signs a person in to an agent, on this machine or on another one. What the
//! agent and the person write meanwhile can hold a code that works once, so it
//! is never logged and never stored.

use std::future::pending;

use anyhow::Result;
use runtime_harness::{
    harness::Harness,
    login::remove_login,
    sign_in::{SignIn, SignInError, sign_out},
    spec::Spec,
};
use runtime_mesh::Stream;
use runtime_protocol::{
    account::{Login, SignInEvent},
    command::{CommandError, ErrorReason},
    id::{AccountId, MachineId},
    mcp::Secret,
    settings::AccountKind,
};
use tokio::sync::mpsc;

use crate::{
    blocking::blocking,
    chats::Chats,
    logins::{IfNotMoved, LoginPlace, is_login_used, turn},
    network::{internal, read_message, write_message},
    refusal::{refusal, refused},
};

const EVENTS_WAITING: usize = 16;

/// A sign-in that was started. Dropping it cancels it.
pub enum SigningIn {
    Here {
        chats: Chats,
        harness: Harness,
        account: Option<AccountId>,
        sign_in: Box<SignIn>,
        place: Option<LoginPlace>,
    },
    There(Stream),
}

impl SigningIn {
    /// Tells `events` everything until it has finished or failed.
    pub async fn run(self, mut inputs: mpsc::Receiver<Secret>, events: mpsc::Sender<SignInEvent>) {
        match self {
            Self::Here {
                chats,
                harness,
                account,
                mut sign_in,
                place: _place,
            } => loop {
                tokio::select! {
                    event = sign_in.next() => {
                        let Some(event) = event else {
                            return;
                        };
                        if event == SignInEvent::Finished {
                            let chats = chats.clone();
                            tokio::spawn(async move {
                                chats.inspect(&[harness]).await;
                                if let Some(account) = account {
                                    let _ = chats.refresh_models(account).await;
                                }
                            });
                        }

                        if events.send(event).await.is_err() {
                            return;
                        }
                    }
                    Some(input) = inputs.recv() => {
                        sign_in.send(&input);
                    }
                }
            },
            Self::There(Stream { mut send, mut recv }) => {
                let sending = async {
                    while let Some(input) = inputs.recv().await {
                        write_message(&mut send, &serde_json::to_vec(&input)?).await?;
                    }

                    pending::<Result<()>>().await
                };
                let receiving = async {
                    loop {
                        let event = read_message(&mut recv).await?;
                        let event: SignInEvent = serde_json::from_slice(&event)?;
                        let is_last =
                            matches!(event, SignInEvent::Finished | SignInEvent::Failed(_));
                        let sent = events.send(event).await;
                        if is_last || sent.is_err() {
                            return Ok(());
                        }
                    }
                };
                let ended = tokio::select! {
                    ended = sending => ended,
                    ended = receiving => ended,
                };
                if ended.is_err() {
                    let lost = "The connection to the other machine was lost. Sign in again";
                    let _ = events.send(SignInEvent::Failed(lost.to_owned())).await;
                }
            }
        }
    }
}

impl Chats {
    pub async fn begin_sign_in(&self, login: Login) -> Result<SigningIn, CommandError> {
        match self.other_machine(&login) {
            Some(machine) => {
                let opened = self.network().open_sign_in(&machine, &login).await;
                opened.map(SigningIn::There)
            }
            None => self.begin_sign_in_here(&login).await,
        }
    }

    async fn begin_sign_in_here(&self, login: &Login) -> Result<SigningIn, CommandError> {
        if login.account.is_some_and(|it| self.network().is_free(it)) {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "Free models need no sign-in",
            ));
        }

        let (harness, spec, place) = self.spec_of(login, IfNotMoved::LeaveBehind).await?;
        let sign_in = SignIn::start(&spec).await.map_err(not_done)?;
        Ok(SigningIn::Here {
            chats: self.clone(),
            harness,
            account: login.account,
            sign_in: Box::new(sign_in),
            place,
        })
    }

    /// Runs a sign-in here for a person at `from`, until it is over or that
    /// machine hangs up.
    pub async fn serve_sign_in(
        &self,
        from: &MachineId,
        login: Login,
        stream: Stream,
    ) -> Result<()> {
        let Stream { mut send, mut recv } = stream;
        let begun = match self.network().may_sign_in_here(from) {
            Ok(()) => self.begin_sign_in_here(&login).await,
            Err(error) => Err(error),
        };
        let (begun, answer) = match begun {
            Ok(begun) => (Some(begun), Ok(())),
            Err(error) => (None, Err(error)),
        };
        write_message(
            &mut send,
            &serde_json::to_vec::<Result<(), CommandError>>(&answer)?,
        )
        .await?;
        let Some(signing_in) = begun else {
            return Ok(());
        };

        let (to_sign_in, inputs) = mpsc::channel(EVENTS_WAITING);
        let (to_person, mut events) = mpsc::channel(EVENTS_WAITING);
        let receiving = async {
            while let Ok(input) = read_message(&mut recv).await {
                let Ok(input) = serde_json::from_slice(&input) else {
                    return;
                };
                let _ = to_sign_in.send(input).await;
            }
        };
        let sending = async {
            while let Some(event) = events.recv().await {
                write_message(&mut send, &serde_json::to_vec(&event)?).await?;
            }

            anyhow::Ok(())
        };
        tokio::select! {
            () = receiving => Ok(()),
            ((), sent) = async { tokio::join!(signing_in.run(inputs, to_person), sending) } => sent,
        }
    }

    pub async fn sign_out(&self, login: Login) -> Result<(), CommandError> {
        match self.other_machine(&login) {
            Some(machine) => self.network().sign_out_there(&machine, &login).await,
            None => self.sign_out_here(&login).await,
        }
    }

    /// For a person at `from`.
    pub async fn sign_out_for(&self, from: &MachineId, login: Login) -> Result<(), CommandError> {
        self.network().may_sign_in_here(from)?;
        self.sign_out_here(&login).await
    }

    async fn sign_out_here(&self, login: &Login) -> Result<(), CommandError> {
        let (harness, spec, place) = self.spec_of(login, IfNotMoved::LeaveBehind).await?;
        let (log, setup) = (self.log(), self.setup().clone());
        let (me, used) = (self.network().machine(), spec.login.clone());
        let is_used =
            blocking(move || is_login_used(&log, &setup, me.as_ref(), harness, used.as_ref()));
        if is_used.await.map_err(refused)? {
            return Err(refusal(
                ErrorReason::Conflict,
                "The agent of a chat is using this login. It stops 30 minutes after its last turn. Sign out then",
            ));
        }

        let signed_out = {
            let _turn = match &spec.login {
                Some(login) => Some(turn(login).await.map_err(unusable_login)?),
                None => None,
            };
            sign_out(&spec).await
        };
        drop(place);
        let earlier = self
            .setup()
            .earlier_login_folder(&login.harness, login.account);
        let is_left_behind = login.sandboxed && spec.login.as_ref() != Some(&earlier);
        let removed = match &signed_out {
            Ok(()) if is_left_behind => blocking(move || remove_login(harness, &earlier)).await,
            _ => Ok(()),
        };
        self.inspect(&[harness]).await;
        removed.map_err(unusable_login)?;
        signed_out.map_err(|error| match error {
            SignInError::AsksQuestions(agent) => {
                let place = spec.login.map_or_else(String::new, |folder| {
                    let folder = folder.display().to_string().replace('\'', r"'\''");
                    format!("XDG_DATA_HOME='{folder}' ")
                });
                refusal(
                    ErrorReason::Unavailable,
                    format!(
                        "{agent} asks which login to remove, so sign out in a terminal on that machine. The command is: {place}opencode auth logout"
                    ),
                )
            }
            error => not_done(error),
        })
    }

    fn other_machine(&self, login: &Login) -> Option<MachineId> {
        let me = self.network().machine();
        login.machine.clone().filter(|it| Some(it) != me.as_ref())
    }

    /// What signs in to the login on this machine, and where the login is if it is for
    /// chats with a policy.
    pub async fn spec_of(
        &self,
        login: &Login,
        if_not_moved: IfNotMoved,
    ) -> Result<(Harness, Spec, Option<LoginPlace>), CommandError> {
        let harness = Harness::from_id(&login.harness).ok_or_else(|| {
            let reason = format!("Mycelium Runtime has no agent called {}", login.harness);
            refusal(ErrorReason::InvalidRequest, reason)
        })?;
        if let Some(account) = &login.account {
            let kind = self.network().account_kind(*account).ok();
            if kind.as_ref().and_then(AccountKind::harness) != Some(&login.harness) {
                return Err(refusal(
                    ErrorReason::InvalidRequest,
                    "This agent has no such account. Add the account first",
                ));
            }
        }

        if login.sandboxed
            && let Some(obstacle) = self.setup().sandbox.obstacle().await
        {
            return Err(refusal(ErrorReason::Unavailable, obstacle));
        }

        let prepared = self.prepared_login_spec(harness, login, if_not_moved);
        let (spec, place) = prepared.await.map_err(unusable_login)?;
        Ok((harness, spec, place))
    }
}

pub fn unusable_login(error: impl Into<anyhow::Error>) -> CommandError {
    let error = error.into();
    internal(format!("The login folder could not be used: {error:#}"))
}

fn not_done(error: SignInError) -> CommandError {
    refusal(ErrorReason::Unavailable, error.to_string())
}
