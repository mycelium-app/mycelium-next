//! OpenBao servers that chats of the network use with a token that they never see. Only
//! control plane nodes hold the tokens, and nothing here tells one.

use std::sync::{MutexGuard as StdMutexGuard, PoisonError};

use runtime_protocol::{
    bao::{self, Action, BAO_TOOLS, BaoRules, BaoTool, BaoTools, CheckedToken, ToolStatus},
    git::{GitToolNames, ToolState},
    id::BaoToolId,
    mcp::Outcome,
};
use runtime_proxy::messages::{
    Reply,
    bao::{Login, Look, Looked, Question, Request, TokenState},
    git::Ended,
};

use super::{
    git::{
        activity::BegunBao, is_server_address, is_token, may_speak_for, not_kept, outcome_of,
        read_or_default, wrong_name,
    },
    *,
};
use crate::{clock::now, git_requests::proxy_is_away};

pub(super) const BAO: &str = "bao";
/// What the names of their tokens start with in the ledger.
pub(super) const TOKENS: &str = "bao_tool/";

const LONGEST_WITHOUT_CHECK: u64 = 60 * 60 * 1000;
const SHORTEST_WITHOUT_CHECK: u64 = 60 * 1000;

/// What a chat's machine says about a request to OpenBao that it passes on.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BaoRequest {
    pub chat: ChatId,
    /// The one in which the machine owns the chat.
    pub term: Term,
    pub tool: BaoToolId,
    pub action: Action,
    /// A person allowed it, or nobody has to.
    pub allowed: bool,
    /// A person was asked about it.
    pub asked: bool,
}

/// Asks for the tool that a request is to use, and what it does there.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BaoChoice {
    pub chat: ChatId,
    pub term: Term,
    /// Its web address.
    pub server: String,
    pub path: String,
    pub wanted: Request,
}

/// What a control plane node chose.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BaoChosen {
    pub tool: BaoToolId,
    pub name: String,
    pub action: Action,
    pub rule: Rule,
}

/// A request that never left the chat's machine.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BaoRefused {
    pub request: BaoRequest,
    pub path: String,
    pub outcome: Outcome,
}

pub enum BaoAnswer {
    Known(bao::Reply),
    /// The proxy of this machine has to find out about this token.
    AskProxy(Login),
}

/// A tool that a request could use, and the token for it.
#[derive(Clone)]
pub struct BaoTry {
    pub tool: BaoToolId,
    pub name: String,
    pub rules: BaoRules,
    pub login: Option<Login>,
}

impl BaoTry {
    pub fn chosen(self, action: Action) -> BaoChosen {
        BaoChosen {
            tool: self.tool,
            rule: rule_for(self.rules, action),
            name: self.name,
            action,
        }
    }
}

/// A request that may go to OpenBao.
pub struct BaoCall {
    pub token: Secret,
    tool: BaoToolId,
    /// `None` if it is not written down.
    action: Option<i64>,
}

/// What OpenBao said last about a token.
#[derive(Clone)]
pub(super) struct KnownToken {
    token: Secret,
    state: ToolState,
    found: Option<TokenState>,
    /// `None` if it has to be checked again at once.
    at: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    Check,
    Renew,
}

impl Network {
    /// Asks one control plane node after another.
    pub async fn ask_about_bao(&self, request: &bao::Request) -> Answer<bao::Reply> {
        self.place()?.ask_control_plane(BAO, request).await
    }

    /// Answers `caller`, the machine that asks, on a control plane node.
    pub async fn answer_bao(&self, caller: &MachineId, request: bao::Request) -> Answer<BaoAnswer> {
        let place = self.place()?;
        let facts = place.facts()?;
        match request {
            bao::Request::ListTools => {
                let tools = place.bao_tools(&facts).await?;
                Ok(BaoAnswer::Known(bao::Reply::Tools(tools)))
            }
            bao::Request::CheckToken { address, token } => {
                rules(&facts.settings)
                    .may_change_settings(caller)
                    .map_err(not_allowed)?;
                check_address(&address)?;
                check_token(&token)?;
                Ok(BaoAnswer::AskProxy(Login { address, token }))
            }
        }
    }

    /// The web addresses of every OpenBao of the network, as this machine knows them.
    pub fn bao_servers(&self) -> BTreeSet<String> {
        let Ok(place) = self.place() else {
            return BTreeSet::new();
        };
        let tools = place.told_bao_tools().0.into_values();
        tools.map(|tool| tool.address).collect()
    }

    /// The address that the `bao` of this group's chats uses by itself: that of the first
    /// tool by name. `None` if the group may use none.
    pub fn default_bao(&self, group: Option<GroupId>) -> Option<String> {
        let tools = self.place().ok()?.told_bao_tools().0.into_values();
        let usable = tools.filter(|tool| tool.rules_of(group) != BaoRules::DENY);
        let first = usable.min_by_key(|tool| tool.name.to_lowercase());
        first.map(|tool| tool.address)
    }

    /// Finds a control plane node that takes the request. The request itself follows on the
    /// stream.
    pub async fn open_bao_request(&self, request: &BaoRequest) -> Answer<ModelStream> {
        self.open_on_control_plane(BAO_REQUEST, request).await
    }

    pub fn may_request_bao(&self, machine: &MachineId, request: &BaoRequest) -> Answer<()> {
        let facts = self.place()?.facts()?;
        may_speak_for(&facts, machine, request.chat, request.term).map(drop)
    }

    pub async fn ask_for_bao_tool(&self, choice: &BaoChoice) -> Answer<Answer<BaoChosen>> {
        let place = self.place()?;
        place.ask_control_plane(CHOOSE_BAO_TOOL, choice).await
    }

    /// The tools at the address, by name. Of those whose rules refuse the request for certain
    /// there is none, and if that leaves nothing, the refusal is written down.
    pub async fn bao_tries(&self, machine: &MachineId, choice: &BaoChoice) -> Answer<Vec<BaoTry>> {
        let place = self.place()?;
        let facts = place.facts()?;
        let group = may_speak_for(&facts, machine, choice.chat, choice.term)?;
        let at_address = tries(&facts, group, &choice.server);
        let Some(first) = at_address.first().cloned() else {
            return Err(no_such_tool());
        };
        let action = match choice.wanted {
            Request::Use { action, .. } => action,
            Request::LookUpToken | Request::LookUpMount => None,
        };
        let may = |it: &BaoTry| match action {
            Some(action) => rule_for(it.rules, action) != Rule::Deny,
            None => it.rules != BaoRules::DENY,
        };
        let usable: Vec<_> = at_address.into_iter().filter(may).collect();
        if !usable.is_empty() {
            return Ok(usable);
        }

        if let Some(action) = action {
            let denied = self.note_denied_bao(machine, choice, first.chosen(action));
            return Err(denied.await?);
        }

        Err(may_not(None))
    }

    /// Writes down what the rules of the chat's group do not allow, and returns what the chat
    /// is told.
    pub async fn note_denied_bao(
        &self,
        machine: &MachineId,
        choice: &BaoChoice,
        denied: BaoChosen,
    ) -> Answer<CommandError> {
        let refused = BaoRefused {
            request: BaoRequest {
                chat: choice.chat,
                term: choice.term,
                tool: denied.tool,
                action: denied.action,
                allowed: false,
                asked: false,
            },
            path: choice.path.clone(),
            outcome: Outcome::Denied,
        };
        self.place()?.keep_refused_bao(machine, &refused).await?;
        Ok(may_not(Some(&denied)))
    }

    /// What decides what an unclear request does, for the tool that it names.
    pub fn look_of(&self, request: &BaoRequest, question: &Question) -> Answer<Look> {
        let facts = self.place()?.facts()?;
        let (tool, name) = tool_at(&facts, request.tool, &question.server)?;
        let login = login_of(&facts, request.tool, &tool).ok_or_else(|| no_token(&name))?;
        Ok(Look {
            login,
            path: question.path.clone(),
            request: question.request,
            is_one_of_several: false,
        })
    }

    /// Decides on a control plane node about a request that `machine` made for a chat, and
    /// writes down what it does. `action` is what this node found that the request does.
    pub async fn call_bao(
        &self,
        machine: &MachineId,
        request: &BaoRequest,
        question: &Question,
        action: Action,
    ) -> Answer<BaoCall> {
        let place = self.place()?;
        let facts = place.facts()?;
        let group = may_speak_for(&facts, machine, request.chat, request.term)?;
        let (tool, name) = tool_at(&facts, request.tool, &question.server)?;
        let rules = tool.rules_of(group);
        let token = login_of(&facts, request.tool, &tool).map(|login| login.token);
        if !matches!(question.request, Request::Use { .. }) {
            if rules == BaoRules::DENY {
                return Err(may_not(None));
            }

            return Ok(BaoCall {
                token: token.ok_or_else(|| no_token(&name))?,
                tool: request.tool,
                action: None,
            });
        }

        let refused = match rule_for(rules, action) {
            Rule::Deny => {
                let denied = BaoChosen {
                    tool: request.tool,
                    name: name.clone(),
                    action,
                    rule: Rule::Deny,
                };
                Some((Outcome::Denied, may_not(Some(&denied))))
            }
            Rule::Ask if !request.allowed || request.action != action => Some((
                Outcome::NotAnswered,
                refusal(
                    ErrorReason::NotAllowed,
                    "A person has to allow this and was not asked. Try again",
                ),
            )),
            _ if token.is_none() => Some((Outcome::ServerFailed, no_token(&name))),
            _ => None,
        };
        let activity = place.git_activity().await?;
        let begun = begun(machine, request, group, name, action, &question.path);
        let id = activity.begin_bao(begun).await;
        let id = id.map_err(|error| not_kept(&error))?;
        match (refused, token) {
            (None, Some(token)) => Ok(BaoCall {
                token,
                tool: request.tool,
                action: Some(id),
            }),
            (refused, _) => {
                let (outcome, error) = refused.unwrap_or_else(|| {
                    let error = refusal(ErrorReason::Internal, "There is no token");
                    (Outcome::ServerFailed, error)
                });
                let kept = activity.finish_bao(id, outcome).await;
                kept.map_err(|error| not_kept(&error))?;
                Err(error)
            }
        }
    }

    /// Writes down how a request ended that [`Network::call_bao`] let through.
    pub async fn end_bao_call(&self, call: BaoCall, ended: &Ended) -> Answer<()> {
        let place = self.place()?;
        if matches!(ended, Ended::Refused { status: 401 | 403 }) {
            let mut known = place.known_bao_tokens();
            let known = known.get_mut(&call.tool);
            if let Some(known) = known.filter(|known| known.token == call.token) {
                known.at = None;
            }
        }

        let Some(action) = call.action else {
            return Ok(());
        };
        let activity = place.git_activity().await?;
        let kept = activity.finish_bao(action, outcome_of(ended)).await;
        kept.map_err(|error| not_kept(&error))
    }

    /// Has a control plane node write down that a person did not allow a request.
    pub async fn note_refused_bao(&self, refused: &BaoRefused) -> Answer<()> {
        let place = self.place()?;
        if place.ledger.is_some() {
            return place.keep_refused_bao(place.mesh.machine(), refused).await;
        }

        place.ask_control_plane(BAO_REFUSED, refused).await
    }

    /// The tokens that this control plane node has to ask OpenBao about now. Only the leader
    /// of the ledger renews one.
    pub fn due_bao_tokens(&self) -> Vec<(BaoToolId, Login, Due)> {
        let Ok(place) = self.place() else {
            return Vec::new();
        };
        let Ok(facts) = place.facts() else {
            return Vec::new();
        };
        let leads = place.leads();
        let now = now();
        let known = place.known_bao_tokens();
        let tools = tools_in(&facts).0.into_iter();
        let due = tools.filter_map(|(id, tool)| {
            let login = login_of(&facts, id, &tool)?;
            let known = known.get(&id).filter(|known| known.token == login.token);
            Some((id, login, due(known, leads, now)?))
        });
        due.collect()
    }

    pub fn keep_bao_token(&self, tool: BaoToolId, token: Secret, answer: Result<Reply>) {
        let Ok(place) = self.place() else {
            return;
        };
        let (state, found) = match answer {
            Ok(Reply::BaoToken(found)) => (ToolState::SignedIn, Some(found)),
            Ok(Reply::LoginRefused) => (ToolState::LoginExpired, None),
            Ok(Reply::Failed { reason }) => (ToolState::Unreachable(reason), None),
            Ok(_) | Err(_) => {
                let reason = "runtime_proxy does not answer".to_owned();
                (ToolState::Unreachable(reason), None)
            }
        };
        let mut all = place.known_bao_tokens();
        let before = all.remove(&tool).filter(|before| before.token == token);
        let has_changed = before.as_ref().is_none_or(|before| {
            before.state != state || (found.is_some() && before.found != found)
        });
        let known = KnownToken {
            token,
            state,
            found: found.or_else(|| before.and_then(|before| before.found)),
            at: Some(now()),
        };
        all.insert(tool, known);
        drop(all);
        if has_changed {
            place.routing.server_changed();
        }
    }
}

impl Place {
    fn told_bao_tools(&self) -> BaoTools {
        self.told_setting(&setting_id())
    }

    fn known_bao_tokens(&self) -> StdMutexGuard<'_, BTreeMap<BaoToolId, KnownToken>> {
        let known = self.bao_tokens.lock();
        known.unwrap_or_else(PoisonError::into_inner)
    }

    async fn bao_tools(&self, facts: &Facts) -> Answer<Vec<ToolStatus>> {
        let activity = self.git_activity().await?;
        let mut statuses = Vec::new();
        for (id, tool) in tools_in(facts).0 {
            let last_used = activity.last_used_bao(id).await;
            let last_used_at = last_used.map_err(|error| not_kept(&error))?;
            let login = login_of(facts, id, &tool);
            let known = self.known_bao_tokens().get(&id).cloned();
            let known =
                known.filter(|it| login.as_ref().is_some_and(|login| login.token == it.token));
            statuses.push(status(id, login.is_some(), known, last_used_at, now()));
        }

        Ok(statuses)
    }

    pub(super) async fn keep_refused_bao(
        &self,
        machine: &MachineId,
        refused: &BaoRefused,
    ) -> Answer<()> {
        let facts = self.facts()?;
        let request = &refused.request;
        let group = may_speak_for(&facts, machine, request.chat, request.term)?;
        let tools = tools_in(&facts).0;
        let tool = tools.get(&request.tool).ok_or_else(no_such_tool)?;
        let name = tool.name.clone();
        let begun = begun(machine, request, group, name, request.action, &refused.path);
        let activity = self.git_activity().await?;
        let kept = async {
            let action = activity.begin_bao(begun).await?;
            activity.finish_bao(action, refused.outcome).await
        };
        kept.await.map_err(|error| not_kept(&error))
    }

    /// A tool that is about to be added can have its token first.
    pub(super) async fn set_bao_token(&self, tool: BaoToolId, token: Option<Secret>) -> Answer<()> {
        token.as_ref().map_or(Ok(()), check_token)?;
        let token = token.as_ref().map(Secret::expose);
        let name = token_name(tool);
        let set = self.ledger()?.set_secret(&name, None, token);
        set.await.map_err(not_changed)
    }
}

fn status(
    tool: BaoToolId,
    has_token: bool,
    known: Option<KnownToken>,
    last_used_at: Option<Timestamp>,
    now: Timestamp,
) -> ToolStatus {
    let unknown = match has_token {
        true => ToolState::Checking,
        false => ToolState::NoToken,
    };
    let state = known.as_ref().map_or(unknown, |known| known.state.clone());
    let found = known.and_then(|known| known.found);
    let was_not_renewed = found.as_ref().is_some_and(|found| is_overdue(found, now));
    let expires_at = found
        .as_ref()
        .and_then(|found| expires_at(found, was_not_renewed));
    let needs_another = state == ToolState::SignedIn && was_not_renewed;
    ToolStatus {
        tool,
        state: match needs_another {
            true => ToolState::LoginExpired,
            false => state,
        },
        renewed_at: found.as_ref().and_then(|found| found.renewed_at),
        expires_at,
        policies: found.map(|found| found.policies).unwrap_or_default(),
        last_used_at,
    }
}

/// How long the token lives in all since it was made or renewed, and how much is left.
fn time_of(found: &TokenState, now: Timestamp) -> Option<(u64, u64)> {
    let ends = found.ends_at?.0;
    let began = found.renewed_at.unwrap_or(found.made_at).0;
    Some((ends.saturating_sub(began), ends.saturating_sub(now.0)))
}

/// Whether the last renewal gave it less than it asked for, so that another gives no more.
fn is_at_its_end(found: &TokenState) -> bool {
    let given = found.renewed_at.and_then(|renewed| time_of(found, renewed));
    given.is_some_and(|(given, _)| given < found.lifetime / 10 * 9)
}

/// Halfway, so that there is time left to try again.
fn is_to_be_renewed(found: &TokenState, now: Timestamp) -> bool {
    let is_half_over = time_of(found, now).is_some_and(|(all, left)| left <= all / 2);
    found.is_renewable && !is_at_its_end(found) && is_half_over
}

/// Whether nobody could renew it although it was time to.
fn is_overdue(found: &TokenState, now: Timestamp) -> bool {
    let is_nearly_over = time_of(found, now).is_some_and(|(all, left)| left <= all / 4);
    is_to_be_renewed(found, now) && is_nearly_over
}

/// `None` if Runtime keeps renewing it, or if it never ends.
fn expires_at(found: &TokenState, was_not_renewed: bool) -> Option<Timestamp> {
    let is_kept = found.is_renewable && !is_at_its_end(found) && !was_not_renewed;
    match is_kept {
        true => found.never_after,
        false => found.ends_at,
    }
}

fn due(known: Option<&KnownToken>, leads: bool, now: Timestamp) -> Option<Due> {
    let Some(known) = known else {
        return Some(Due::Check);
    };
    let Some(at) = known.at else {
        return Some(Due::Check);
    };
    let found = known.found.as_ref();
    let left = found.and_then(|found| time_of(found, now));
    let is_to_be_renewed = found.is_some_and(|found| is_to_be_renewed(found, now));
    let wait = match known.state {
        ToolState::SignedIn if is_to_be_renewed => SHORTEST_WITHOUT_CHECK,
        ToolState::SignedIn => left.map_or(LONGEST_WITHOUT_CHECK, |(_, left)| left / 8),
        ToolState::Unreachable(_) => SHORTEST_WITHOUT_CHECK,
        _ => LONGEST_WITHOUT_CHECK,
    };
    let wait = wait.clamp(SHORTEST_WITHOUT_CHECK, LONGEST_WITHOUT_CHECK);
    if now.0 < at.0 + wait {
        return None;
    }

    match leads && is_to_be_renewed && known.state != ToolState::LoginExpired {
        true => Some(Due::Renew),
        false => Some(Due::Check),
    }
}

pub(super) fn setting_id() -> SettingId {
    SettingId::Named(BAO_TOOLS.to_owned())
}

pub(super) fn token_name(tool: BaoToolId) -> String {
    format!("{TOKENS}{tool}")
}

pub(super) fn tools_in(facts: &Facts) -> BaoTools {
    read_or_default(facts.settings.get(&setting_id()))
}

/// As [`git::remove_with_groups`].
pub(super) fn remove_with_groups(
    facts: &Facts,
    changes: &mut SettingChanges,
    based_on: &mut SettingChanges,
) -> bool {
    let forget = |BaoTools(tools): &mut BaoTools, is_gone: &dyn Fn(&GroupId) -> bool| {
        for tool in tools.values_mut() {
            tool.rules.retain(|group, _| !is_gone(group));
        }
    };
    git::remove_groups_from(&setting_id(), forget, facts, changes, based_on)
}

fn rule_for(rules: BaoRules, action: Action) -> Rule {
    match action {
        Action::Read | Action::List => rules.read,
        Action::Write => rules.write,
        Action::Delete => rules.delete,
    }
}

/// By name.
fn tries(facts: &Facts, group: Option<GroupId>, server: &str) -> Vec<BaoTry> {
    let tools = tools_in(facts).0.into_iter();
    let at_address = tools.filter(|(_, tool)| tool.address == server);
    let mut found: Vec<_> = at_address
        .map(|(id, tool)| BaoTry {
            tool: id,
            rules: tool.rules_of(group),
            login: login_of(facts, id, &tool),
            name: tool.name,
        })
        .collect();
    found.sort_by_key(|it| it.name.to_lowercase());
    found
}

/// The token of a tool goes to the tool's own address only.
fn tool_at(facts: &Facts, id: BaoToolId, server: &str) -> Answer<(BaoTool, String)> {
    let tool = tools_in(facts).0.remove(&id);
    let tool = tool.filter(|tool| tool.address == server);
    let tool = tool.ok_or_else(no_such_tool)?;
    let name = tool.name.clone();
    Ok((tool, name))
}

fn login_of(facts: &Facts, id: BaoToolId, tool: &BaoTool) -> Option<Login> {
    let token = facts.secrets.get(&token_name(id))?;
    Some(Login {
        address: tool.address.clone(),
        token: Secret::new(token),
    })
}

fn begun(
    machine: &MachineId,
    request: &BaoRequest,
    group: Option<GroupId>,
    tool_name: String,
    action: Action,
    path: &str,
) -> BegunBao {
    BegunBao {
        chat: request.chat,
        group,
        worker: machine.clone(),
        tool: request.tool,
        tool_name,
        action,
        path: path.to_owned(),
        asked: request.asked,
    }
}

fn check_address(address: &str) -> Answer<()> {
    if is_server_address(address) {
        return Ok(());
    }

    Err(refusal(
        ErrorReason::InvalidRequest,
        format!(
            "{address} is not the address of an OpenBao server. Enter one such as https://bao.example.com"
        ),
    ))
}

fn check_token(token: &Secret) -> Answer<()> {
    if is_token(token) {
        return Ok(());
    }

    Err(refusal(
        ErrorReason::InvalidRequest,
        "Enter the token as OpenBao shows it, without spaces",
    ))
}

pub(super) fn check(value: &RawJson) -> Answer<()> {
    check_readable::<BaoTools>("The tools", value)?;
    let BaoTools(tools) = value.read().unwrap_or_default();
    for tool in tools.values() {
        check_address(&tool.address)?;
    }

    let wrong = wrong_name(tools.values().map(|tool| &tool.name));
    wrong.map_or(Ok(()), |wrong| {
        Err(refusal(ErrorReason::InvalidRequest, wrong))
    })
}

/// Why the names of the OpenBao tools and of the Git tools do not go together. A name whose
/// Git tool is gone is free.
pub(super) fn name_taken_twice(facts: &Facts) -> Option<String> {
    let BaoTools(tools) = tools_in(facts);
    let git_tools = git::tools_in(facts).0;
    let GitToolNames(names) = git::names_in(facts);
    let of_git = names.iter().filter(|(id, _)| git_tools.contains_key(id));
    let of_git = of_git.map(|(_, name)| name);
    wrong_name(of_git.chain(tools.values().map(|tool| &tool.name)))
}

/// Whether every tool that stays keeps its server, so that no token goes to another one.
pub(super) fn keep_their_servers(before: &Facts, after: &Facts) -> bool {
    let after = tools_in(after);
    tools_in(before).0.iter().all(|(id, was)| {
        let is = after.0.get(id);
        is.is_none_or(|is| is.address == was.address)
    })
}

/// What the proxy of this control plane node found about a request at a tool.
pub fn found(name: &str, path: &str, answer: Result<Reply>) -> Answer<Option<Action>> {
    match answer {
        Ok(Reply::Looked(Looked::May(action))) => Ok(Some(action)),
        Ok(Reply::Looked(Looked::MayNot) | Reply::LoginRefused) => Ok(None),
        Ok(Reply::Looked(Looked::NeverPassedOn)) => Err(refusal(
            ErrorReason::NotAllowed,
            format!(
                "Runtime does not pass on requests for the system, the logins or the tokens of OpenBao, and {path} is one"
            ),
        )),
        Ok(Reply::Failed { reason }) => Err(refusal(
            ErrorReason::Unavailable,
            format!("{name} did not say who may use {path}. {reason}"),
        )),
        Ok(_) | Err(_) => Err(proxy_is_away()),
    }
}

fn no_such_tool() -> CommandError {
    refusal(
        ErrorReason::NotAllowed,
        "This address is not one of an OpenBao tool of the network",
    )
}

/// `None` if the group may do nothing at all there.
fn may_not(denied: Option<&BaoChosen>) -> CommandError {
    let reason = match denied {
        Some(BaoChosen { name, action, .. }) => {
            let act = match action {
                Action::Read => "read",
                Action::List => "list what is",
                Action::Write => "write or sign",
                Action::Delete => "delete",
            };
            format!("This chat's group may not {act} at {name}")
        }
        None => "This chat's group may not use this OpenBao".to_owned(),
    };
    refusal(ErrorReason::NotAllowed, reason)
}

pub fn no_token(tool: &str) -> CommandError {
    refusal(
        ErrorReason::SignInNeeded,
        format!("{tool} has no token. Add one on the Tools page"),
    )
}

pub fn checked(found: TokenState) -> CheckedToken {
    CheckedToken {
        expires_at: expires_at(&found, false),
        policies: found.policies,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 60 * 60 * 1000;
    const START: u64 = 1_798_761_600_000;

    /// Made at the start, for 24 hours.
    fn renewable() -> TokenState {
        TokenState {
            policies: vec!["harvest".to_owned()],
            is_renewable: true,
            ends_at: Some(at(24)),
            never_after: None,
            made_at: at(0),
            renewed_at: None,
            lifetime: 24 * HOUR,
        }
    }

    fn at(hours: u64) -> Timestamp {
        Timestamp(START + hours * HOUR)
    }

    fn known(found: TokenState, checked: Timestamp) -> KnownToken {
        KnownToken {
            token: Secret::new("s.made-up"),
            state: ToolState::SignedIn,
            found: Some(found),
            at: Some(checked),
        }
    }

    fn shown(found: TokenState, now: Timestamp) -> (ToolState, Option<Timestamp>) {
        let known = known(found, now);
        let status = status(BaoToolId::generate(), true, Some(known), None, now);
        (status.state, status.expires_at)
    }

    #[test]
    fn only_the_leader_renews_a_token_and_does_so_halfway() {
        let token = known(renewable(), at(0));
        assert_eq!(due(Some(&token), true, at(0)), None);
        assert_eq!(due(Some(&token), true, at(11)), Some(Due::Check));
        assert_eq!(due(Some(&token), true, at(12)), Some(Due::Renew));
        assert_eq!(due(Some(&token), false, at(12)), Some(Due::Check));

        let renewed = TokenState {
            renewed_at: Some(at(12)),
            ends_at: Some(at(36)),
            ..renewable()
        };
        assert_eq!(shown(renewed.clone(), at(12)), (ToolState::SignedIn, None));
        let renewed = known(renewed, at(12));
        assert_eq!(due(Some(&renewed), true, at(23)), Some(Due::Check));
        assert_eq!(due(Some(&renewed), true, at(24)), Some(Due::Renew));
    }

    #[test]
    fn a_token_is_checked_at_once_when_it_is_new_or_was_refused_and_else_each_hour() {
        assert_eq!(due(None, false, at(0)), Some(Due::Check));
        let mut token = known(
            TokenState {
                ends_at: None,
                is_renewable: false,
                ..renewable()
            },
            at(0),
        );
        let soon = Timestamp(at(1).0 - 1);
        assert_eq!(due(Some(&token), true, soon), None);
        assert_eq!(due(Some(&token), true, at(1)), Some(Due::Check));
        token.at = None;
        assert_eq!(due(Some(&token), true, at(0)), Some(Due::Check));
        token.at = Some(at(0));
        token.state = ToolState::Unreachable("made up".to_owned());
        let minute = Timestamp(at(0).0 + 60_000);
        assert_eq!(due(Some(&token), true, minute), Some(Due::Check));
    }

    #[test]
    fn a_tool_needs_a_new_token_once_nobody_could_renew_it() {
        assert_eq!(shown(renewable(), at(17)), (ToolState::SignedIn, None));
        assert_eq!(
            shown(renewable(), at(18)),
            (ToolState::LoginExpired, Some(at(24)))
        );
    }

    #[test]
    fn a_token_that_is_added_late_is_renewed_within_a_minute() {
        let token = known(renewable(), at(20));
        let minute = Timestamp(at(20).0 + 60_000);
        assert_eq!(due(Some(&token), true, minute), Some(Due::Renew));
        assert_eq!(due(Some(&token), false, minute), Some(Due::Check));
        assert_eq!(checked(renewable()).expires_at, None);
    }

    #[test]
    fn an_end_is_shown_only_where_renewing_does_not_help() {
        let fixed = TokenState {
            is_renewable: false,
            ..renewable()
        };
        assert_eq!(shown(fixed, at(1)), (ToolState::SignedIn, Some(at(24))));
        let never = TokenState {
            is_renewable: false,
            ends_at: None,
            ..renewable()
        };
        assert_eq!(shown(never, at(1)), (ToolState::SignedIn, None));
        let limited = TokenState {
            never_after: Some(at(100)),
            ..renewable()
        };
        assert_eq!(shown(limited, at(1)), (ToolState::SignedIn, Some(at(100))));
        let cut_short = TokenState {
            renewed_at: Some(at(90)),
            ends_at: Some(at(100)),
            ..renewable()
        };
        assert_eq!(
            shown(cut_short.clone(), at(99)),
            (ToolState::SignedIn, Some(at(100)))
        );
        let token = known(cut_short, at(90));
        assert_eq!(due(Some(&token), true, at(99)), Some(Due::Check));
    }
}
