//! Carries the OpenBao requests of chats, in the way of their Git requests: from the proxy of
//! a chat's machine to a control plane node, which has the token. A person is asked on the
//! chat's machine.

use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

use anyhow::{Result, anyhow};
use runtime_protocol::{
    bao::{self, Action},
    command::{CommandError, ErrorReason},
    id::{BaoToolId, MachineId},
    mcp::Outcome,
    settings::Rule,
};
use runtime_proxy::messages::{
    self, Caller, Command, Reply,
    bao::{Answer, Look, Question, Request, Serve},
    git::Ended,
};
use serde::{Deserialize, Serialize};
use tokio::{io::BufReader, net::UnixStream};
use uuid::Uuid;

use crate::{
    approvals,
    chats::Chats,
    git_requests::{By, GitCaller, no_pass, proxy_is_away},
    network::{
        ModelStream,
        bao::{
            BaoAnswer, BaoCall, BaoChoice, BaoChosen, BaoRefused, BaoRequest, BaoTry, Due, checked,
            found, no_token,
        },
        is_worth_asking_another,
    },
    providers::carry,
    refusal::refusal,
};

/// What a person is asked about, each time.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BaoQuestion {
    pub tool: BaoToolId,
    /// Such as `secret/data/harvest`.
    pub path: String,
    /// As in the title of the question.
    pub act: String,
}

/// Requests of other machines that the proxy of this control plane node has.
#[derive(Default)]
pub struct ServedBao(Mutex<BTreeMap<String, BaoRequest>>);

impl ServedBao {
    fn requests(&self) -> MutexGuard<'_, BTreeMap<String, BaoRequest>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

enum Way {
    Here(BaoCall),
    Through(ModelStream),
}

impl Chats {
    /// Answers about the OpenBao tools of the network.
    pub async fn bao(&self, request: bao::Request) -> Result<bao::Reply, CommandError> {
        let network = self.network();
        if let Some(me) = network.machine().filter(|_| network.is_control_plane()) {
            let answer = self.answer_bao(&me, request.clone()).await;
            if !matches!(&answer, Err(error) if is_worth_asking_another(error)) {
                return answer;
            }
        }

        network.ask_about_bao(&request).await
    }

    /// The same for `caller`, the machine that asks this control plane node.
    pub async fn answer_bao(
        &self,
        caller: &MachineId,
        request: bao::Request,
    ) -> Result<bao::Reply, CommandError> {
        let login = match self.network().answer_bao(caller, request).await? {
            BaoAnswer::Known(reply) => return Ok(reply),
            BaoAnswer::AskProxy(login) => login,
        };
        match self.setup().proxy.ask(&Command::CheckBaoToken(login)).await {
            Ok(Reply::BaoToken(found)) => Ok(bao::Reply::Checked(checked(found))),
            Ok(Reply::LoginRefused) => Err(refusal(
                ErrorReason::SignInNeeded,
                "OpenBao refuses the token, or its policies do not let it look itself up. Enter another one",
            )),
            Ok(Reply::Failed { reason }) => Err(refusal(ErrorReason::Unavailable, reason)),
            Ok(_) | Err(_) => Err(proxy_is_away()),
        }
    }

    /// Finds out whether the tokens of this control plane node work, and renews those that
    /// are due.
    pub async fn look_after_bao(&self) {
        let network = self.network();
        let proxy = &self.setup().proxy;
        for (tool, login, due) in network.due_bao_tokens() {
            let token = login.token.clone();
            let renewed = match due {
                Due::Renew => proxy.ask(&Command::RenewBaoToken(login.clone())).await.ok(),
                Due::Check => None,
            };
            let answer = match renewed {
                Some(renewed @ Reply::BaoToken(_)) => Ok(renewed),
                _ => proxy.ask(&Command::CheckBaoToken(login)).await,
            };
            network.keep_bao_token(tool, token, answer);
        }
    }

    /// Answers the proxy of this machine about one request to OpenBao.
    pub async fn answer_bao_question(
        &self,
        mut stream: BufReader<UnixStream>,
        question: Question,
    ) -> Result<()> {
        let way = match &question.caller {
            Caller::Chat { machine, .. } => {
                let number = question.number.as_deref().unwrap_or_default();
                let request = self.served_bao().requests().remove(number);
                match request {
                    Some(request) => self.call_bao(machine, &request, &question).await,
                    None => Err(no_pass()),
                }
            }
            Caller::Pass(shown) => {
                let Some(way) = self.pass_bao_on(shown, &question, &mut stream).await else {
                    return Ok(());
                };
                way
            }
        };
        match way {
            Ok(Way::Here(call)) => {
                let token = call.token.clone();
                messages::write(&mut stream, &Answer::Call { token }).await?;
                let ended: Ended = messages::read(&mut stream).await?;
                let kept = self.network().end_bao_call(call, &ended).await;
                kept.map_err(|error| anyhow!(error.message))
            }
            Ok(Way::Through(node)) => {
                messages::write(&mut stream, &Answer::PassOn).await?;
                carry(stream, node).await
            }
            Err(CommandError { message, .. }) => {
                messages::write(&mut stream, &Answer::Refuse { reason: message }).await?;
                Ok(())
            }
        }
    }

    /// For a request of this machine's own chat. `None` if `bao` left while a person was
    /// asked.
    async fn pass_bao_on(
        &self,
        shown: &str,
        question: &Question,
        stream: &mut BufReader<UnixStream>,
    ) -> Option<Result<Way, CommandError>> {
        let network = self.network();
        let me = network.machine().filter(|_| network.is_control_plane());
        let chosen = async {
            let GitCaller { chat, term, by, .. } = self.git_caller(shown).await?;
            if by == By::Clone {
                return Err(no_pass());
            }

            let choice = BaoChoice {
                chat,
                term,
                server: question.server.clone(),
                path: question.path.clone(),
                wanted: question.request,
            };
            let chosen = match &me {
                Some(me) => self.choose_bao_tool(me, &choice).await?,
                None => network.ask_for_bao_tool(&choice).await?,
            };
            Ok((choice, chosen?))
        };
        let (choice, chosen) = match chosen.await {
            Ok(chosen) => chosen,
            Err(error) => return Some(Err(error)),
        };
        let mut request = BaoRequest {
            chat: choice.chat,
            term: choice.term,
            tool: chosen.tool,
            action: chosen.action,
            allowed: true,
            asked: false,
        };
        let is_use = matches!(question.request, Request::Use { .. });
        if is_use && chosen.rule != Rule::Allow {
            let (asks, title, description) = asked_about(&chosen, &question.path);
            let asks = approvals::Question::Bao(asks);
            let asked = self.ask_person(choice.chat, asks, title, description, stream);
            let answer = asked.await;
            request.asked = true;
            request.allowed = answer == Some(true);
            if !request.allowed {
                let refused = BaoRefused {
                    request,
                    path: question.path.clone(),
                    outcome: match answer {
                        Some(_) => Outcome::Rejected,
                        None => Outcome::NotAnswered,
                    },
                };
                if let Err(error) = network.note_refused_bao(&refused).await {
                    eprintln!(
                        "What a person did not allow at OpenBao is not in the activity: {}",
                        error.message
                    );
                }

                answer?;
                return Some(Err(refusal(
                    ErrorReason::NotAllowed,
                    "A person did not allow this",
                )));
            }
        }

        Some(match &me {
            Some(me) => self.call_bao(me, &request, question).await,
            None => network.open_bao_request(&request).await.map(Way::Through),
        })
    }

    /// Finds out on this control plane node which tool a request of `machine` is to use, and
    /// what it does there. The inner answer is that none can be used, or that OpenBao does
    /// not say.
    pub async fn choose_bao_tool(
        &self,
        machine: &MachineId,
        choice: &BaoChoice,
    ) -> Result<Result<BaoChosen, CommandError>, CommandError> {
        let network = self.network();
        let tries = network.bao_tries(machine, choice).await?;
        let known = match choice.wanted {
            Request::Use { action, .. } => action,
            Request::LookUpToken | Request::LookUpMount => Some(Action::Read),
        };
        let is_one_of_several = tries.len() > 1;
        if let (Some(action), false) = (known, is_one_of_several) {
            let only = tries.into_iter().next();
            return Ok(only.map(|only| only.chosen(action)).ok_or_else(no_pass));
        }

        let is_use = matches!(choice.wanted, Request::Use { .. });
        let mut refused = Vec::new();
        let mut denied = None;
        let mut without_token = None;
        for tried in tries {
            let BaoTry { name, login, .. } = tried.clone();
            let Some(login) = login else {
                without_token.get_or_insert(name);
                continue;
            };
            let look = Look {
                login,
                path: choice.path.clone(),
                request: choice.wanted,
                is_one_of_several,
            };
            match self.look_at_bao(&name, look).await {
                Ok(Some(action)) => {
                    let chosen = tried.chosen(action);
                    if !is_use || chosen.rule != Rule::Deny {
                        return Ok(Ok(chosen));
                    }

                    denied.get_or_insert(chosen);
                }
                Ok(None) => refused.push(name),
                Err(error) => return Ok(Err(error)),
            }
        }

        if let Some(denied) = denied {
            let noted = network.note_denied_bao(machine, choice, denied).await?;
            return Ok(Err(noted));
        }

        if let (Some(name), true) = (&without_token, refused.is_empty()) {
            return Ok(Err(no_token(name)));
        }

        let problem = format!(
            "No token that this chat may use reaches {}. Runtime asked OpenBao about {}",
            choice.path,
            refused.join(", ")
        );
        Ok(Err(refusal(ErrorReason::NotAllowed, problem)))
    }

    async fn look_at_bao(&self, name: &str, look: Look) -> Result<Option<Action>, CommandError> {
        let path = look.path.clone();
        let answer = self.setup().proxy.ask(&Command::LookAtBao(look)).await;
        found(name, &path, answer)
    }

    async fn call_bao(
        &self,
        machine: &MachineId,
        request: &BaoRequest,
        question: &Question,
    ) -> Result<Way, CommandError> {
        let network = self.network();
        let action = match question.request {
            Request::Use {
                action: Some(action),
                ..
            } => action,
            Request::Use { action: None, .. } => {
                let look = network.look_of(request, question)?;
                let found = self.look_at_bao("OpenBao", look).await?;
                found.ok_or_else(|| {
                    refusal(
                        ErrorReason::NotAllowed,
                        "OpenBao no longer says what is at this path. Try again",
                    )
                })?
            }
            Request::LookUpToken | Request::LookUpMount => Action::Read,
        };
        let called = network.call_bao(machine, request, question, action).await;
        called.map(Way::Here)
    }

    /// Hands a request from another machine to the proxy of this control plane node.
    pub async fn serve_bao_request(
        &self,
        machine: MachineId,
        request: BaoRequest,
        mut stream: ModelStream,
    ) -> Result<()> {
        let allowed = self.network().may_request_bao(&machine, &request);
        stream.accept(&allowed).await?;
        allowed.map_err(|error| anyhow!(error.message))?;
        let mut proxy = BufReader::new(self.setup().proxy.connect().await?);
        let number = Uuid::new_v4().simple().to_string();
        let serve = Serve {
            machine,
            chat: request.chat,
            number: number.clone(),
        };
        self.served_bao().requests().insert(number.clone(), request);
        let served = async {
            messages::write(&mut proxy, &Command::ServeBao(serve)).await?;
            carry(proxy, stream).await
        };
        let served = served.await;
        self.served_bao().requests().remove(&number);
        served
    }
}

/// The question, and its title and text for a person.
fn asked_about(chosen: &BaoChosen, path: &str) -> (BaoQuestion, String, String) {
    let (act, description) = match chosen.action {
        Action::Read => ("read", "The chat sees what OpenBao answers."),
        Action::List => ("list", "The chat sees the names of what is there."),
        Action::Write => (
            "write to",
            "This can also be a signature or another use of a key. What the chat sends is not shown here.",
        ),
        Action::Delete => ("delete", "It may not be possible to get it back."),
    };
    let question = BaoQuestion {
        tool: chosen.tool,
        path: path.to_owned(),
        act: act.to_owned(),
    };
    let title = format!(
        "Mycelium Runtime asks: may this chat {act} {path} at {}?",
        chosen.name
    );
    (question, title, description.to_owned())
}
