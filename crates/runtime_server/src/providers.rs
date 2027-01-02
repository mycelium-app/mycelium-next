//! Which provider an agent's model request may use, and the way there.
//!
//! An agent gets a pass where its key would go. The pass counts only while the
//! file beside the chat's agent holds the same one, and while this machine owns
//! the chat.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    str::FromStr,
    sync::{Mutex, PoisonError},
};

use anyhow::{Context, Result, anyhow};
use runtime_harness::{
    harness::Harness,
    spec::{self, Key},
};
use runtime_protocol::{
    command::{CommandError, ErrorReason, SecretChange},
    id::{AccountId, ChatId, HarnessId, MachineId, Term},
    mcp::Secret,
    settings::{AccountKind, ApiFormat},
};
use runtime_proxy::messages::{self, Answer, Asked, Caller, Command, KeyCheck, Question, Reply};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{BufReader, copy_bidirectional, join},
    net::{UnixListener, UnixStream},
};
use uuid::Uuid;

use crate::{
    blocking::blocking, chats::Chats, clock::now, files::write_private, folders::make_private,
    network::ModelStream, refusal::refusal, rights::Right, setup::Setup, socket::accept,
};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Pass {
    account: AccountId,
    format: ApiFormat,
    proof: String,
}

impl Pass {
    fn shown_by(&self, chat: ChatId) -> String {
        format!("{chat}.{}", self.proof)
    }
}

/// A chat that wants to use an account, and the term its machine has it in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRequest {
    pub chat: ChatId,
    pub term: Term,
    pub account: AccountId,
}

/// What other machines' chats asked this control plane node for.
#[derive(Default)]
pub struct Served(Mutex<BTreeMap<(MachineId, ChatId), ModelRequest>>);

impl Served {
    fn remember(&self, machine: MachineId, request: ModelRequest) {
        let mut served = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        served.insert((machine, request.chat), request);
    }

    fn newest_of(&self, machine: &MachineId, chat: ChatId) -> Option<ModelRequest> {
        let served = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        served.get(&(machine.clone(), chat)).copied()
    }
}

impl Setup {
    /// Makes a pass for the chat's next agent. An account without API formats is
    /// not used through a provider, and takes the chat's pass away.
    pub async fn choose_provider(
        &self,
        chat: ChatId,
        harness: &HarnessId,
        account: Option<(AccountId, BTreeSet<ApiFormat>)>,
    ) -> Result<Option<spec::Provider>> {
        let Some((account, formats)) = account else {
            let file = self.pass_file(chat);
            let removed = blocking(move || fs::remove_file(file)).await;
            return match removed {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
                _ => Ok(None),
            };
        };
        let spoken = Harness::from_id(harness).map_or(&[][..], Harness::api_formats);
        let format = spoken
            .iter()
            .copied()
            .find(|format| formats.contains(format))
            .context("the agent and the account have no API format in common")?;
        let is_kept = |pass: &Pass| pass.account == account && pass.format == format;
        if self.pass(chat).await.as_ref().is_some_and(is_kept) {
            return self.provider(chat).await;
        }

        let pass = serde_json::to_vec(&Pass {
            account,
            format,
            proof: Uuid::new_v4().simple().to_string(),
        })?;
        let (folder, file) = (self.agent_folder(chat), self.pass_file(chat));
        blocking(move || {
            make_private(&folder)?;
            write_private(&file, &pass)
        })
        .await?;
        self.provider(chat).await
    }

    /// What the chat's agent was given, with the proxy running for it. `None` if
    /// it uses a login.
    pub async fn provider(&self, chat: ChatId) -> Result<Option<spec::Provider>> {
        let Some(pass) = self.pass(chat).await else {
            return Ok(None);
        };
        let port = self.proxy.port().await?;
        Ok(Some(spec::Provider {
            format: pass.format,
            address: format!("http://127.0.0.1:{port}"),
            key: Key(pass.shown_by(chat)),
        }))
    }

    async fn pass(&self, chat: ChatId) -> Option<Pass> {
        let file = self.pass_file(chat);
        let pass = blocking(move || fs::read(file)).await.ok()?;
        serde_json::from_slice(&pass).ok()
    }
}

impl Chats {
    /// Answers the proxy of this machine for as long as the server runs.
    pub async fn answer_proxy(&self, questions: UnixListener) {
        loop {
            let stream = accept(|| questions.accept()).await;
            let chats = self.clone();
            tokio::spawn(async move {
                if let Err(error) = chats.answer_question(stream).await {
                    eprintln!("A request of an agent was cut off: {error:#}");
                }
            });
        }
    }

    /// Asks the provider through the proxy of this machine whether it takes the
    /// key. Nothing is saved.
    pub async fn check_account(&self, kind: AccountKind, key: Secret) -> Result<(), CommandError> {
        let AccountKind::ApiKey { address, .. } = kind else {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "This account does not use an API key. Sign in to it instead",
            ));
        };
        match self.check_key(address, key).await? {
            KeyCheck::Works => Ok(()),
            KeyCheck::Refused { reason } => Err(refusal(ErrorReason::InvalidRequest, reason)),
            KeyCheck::Unknown { reason } => Err(refusal(ErrorReason::Unavailable, reason)),
        }
    }

    /// Finds out about a new API key after it is saved, without letting the
    /// person wait for the provider.
    pub async fn set_secret(&self, change: SecretChange) -> Result<(), CommandError> {
        let set_at = now();
        self.network().set_secret(change.clone()).await?;
        let SecretChange::Account { account, key } = change else {
            return Ok(());
        };
        let routing = self.network().routing().clone();
        routing.replace_key(account, set_at).await;
        let kind = self.network().account_kind(account)?;
        let (Some(key), AccountKind::ApiKey { address, .. }) = (key, kind) else {
            return Ok(());
        };
        let chats = self.clone();
        tokio::spawn(async move {
            let works = match chats.check_key(address, key).await {
                Ok(KeyCheck::Works) => true,
                Ok(KeyCheck::Refused { .. }) => false,
                Ok(KeyCheck::Unknown { .. }) | Err(_) => return,
            };
            routing.record_key(account, set_at, works).await;
            if works {
                let _ = chats.refresh_models(account).await;
            }
        });
        Ok(())
    }

    async fn check_key(&self, address: String, key: Secret) -> Result<KeyCheck, CommandError> {
        let key = key.expose().to_owned();
        let command = Command::CheckKey(messages::Provider { address, key });
        let unavailable = |reason: String| refusal(ErrorReason::Unavailable, reason);
        match self.setup().proxy.ask(&command).await {
            Ok(Reply::KeyChecked(check)) => Ok(check),
            Ok(Reply::Failed { reason }) => Err(unavailable(reason)),
            Ok(_) | Err(_) => Err(unavailable(
                "The key could not be checked, because runtime_proxy does not answer".to_owned(),
            )),
        }
    }

    async fn answer_question(&self, stream: UnixStream) -> Result<()> {
        let mut stream = BufReader::new(stream);
        let question = match messages::read(&mut stream).await? {
            Asked::Model(question) => question,
            Asked::Git(question) => return self.answer_git_question(stream, question).await,
            Asked::Bao(question) => return self.answer_bao_question(stream, question).await,
        };
        let (answer, passed_on) = match self.route_question(&question).await {
            Ok(Way::Here(call)) => (call, None),
            Ok(Way::Through(node)) => (Answer::PassOn, Some(node)),
            Err(CommandError { message, .. }) => (Answer::Refuse { reason: message }, None),
        };
        messages::write(&mut stream, &answer).await?;
        match passed_on {
            Some(node) => carry(stream, node).await,
            None => Ok(()),
        }
    }

    async fn route_question(&self, question: &Question) -> Result<Way, CommandError> {
        let (machine, request) = self.asked_by(&question.caller).await?;
        let network = self.network();
        if network.is_control_plane() {
            let provider = network.provider(&machine, request, question)?;
            let account = request.account;
            self.used_keys().note(account);
            return Ok(Way::Here(Answer::Call { account, provider }));
        }

        Ok(Way::Through(network.open_model_request(request).await?))
    }

    async fn asked_by(&self, caller: &Caller) -> Result<(MachineId, ModelRequest), CommandError> {
        match caller {
            Caller::Chat { machine, chat } => {
                let request = self.served().newest_of(machine, *chat);
                Ok((machine.clone(), request.ok_or_else(no_pass)?))
            }
            Caller::Pass(shown) => {
                let chat = shown
                    .split_once('.')
                    .map(|(chat, _)| ChatId::from_str(chat));
                let Some(Ok(chat)) = chat else {
                    return Err(no_pass());
                };
                let pass = self.setup().pass(chat).await.ok_or_else(no_pass)?;
                let Right::Owned { term, .. } = self.network().right(chat) else {
                    return Err(no_pass());
                };
                if pass.shown_by(chat) != *shown {
                    return Err(no_pass());
                }

                let account = pass.account;
                let machine = self.network().machine().ok_or_else(no_pass)?;
                Ok((
                    machine,
                    ModelRequest {
                        chat,
                        term,
                        account,
                    },
                ))
            }
        }
    }

    /// Hands a request from another machine to the proxy of this control plane
    /// node.
    pub async fn serve_model_request(
        &self,
        machine: MachineId,
        request: ModelRequest,
        mut stream: ModelStream,
    ) -> Result<()> {
        let allowed = self.network().may_request_model(&machine, request);
        stream.accept(&allowed).await?;
        allowed.map_err(|error| anyhow!(error.message))?;
        self.served().remember(machine.clone(), request);
        let mut proxy = BufReader::new(self.setup().proxy.connect().await?);
        let chat = request.chat;
        messages::write(&mut proxy, &Command::Serve { machine, chat }).await?;
        carry(proxy, stream).await
    }
}

enum Way {
    Here(Answer),
    Through(ModelStream),
}

/// Both directions, until both have ended. A connection that breaks breaks for
/// the other side too.
pub async fn carry(
    mut proxy: BufReader<UnixStream>,
    ModelStream(stream): ModelStream,
) -> Result<()> {
    let mut stream = join(stream.recv, stream.send);
    copy_bidirectional(&mut proxy, &mut stream).await?;
    Ok(())
}

fn no_pass() -> CommandError {
    refusal(
        ErrorReason::NotAllowed,
        "This chat may not use an API key from this machine any more",
    )
}
