//! Git servers that chats of the network use with one login. Only control plane nodes hold
//! the tokens, and nothing here tells one.

use std::{
    cmp::Reverse,
    sync::{MutexGuard as StdMutexGuard, PoisonError},
};

use reqwest::Url;
use runtime_protocol::{
    bao::RecordedAction as RecordedBao,
    git::{
        self, Action, ActionFilter, CheckedToken, GIT_TOOL_NAMES, GIT_TOOLS, GitRef, GitRules,
        GitTool, GitToolNames, GitTools, LONGEST_TOOL_NAME, RecordedAction, Repository, ToolState,
        ToolStatus,
    },
    id::GitToolId,
    mcp::{CallPages, CallPosition, MOST_CALLS_AT_ONCE, MissingCalls, MissingReason, Outcome},
};

use runtime_proxy::messages::{
    self, Command, Reply,
    git::{Change, ChangeKind, Ended, ListRepositories, Login, Session},
};

use self::{
    activity::{Activity, ActivityError, Begun},
    choice::Used,
};
use super::{
    tools::{NODE_LISTS_CALLS_WITHIN, older_on_node},
    *,
};
use crate::git_questions::{GitUse, Verdict, judge};

pub(super) mod activity;
pub mod choice;

pub(super) const GIT: &str = "git";
/// What the names of their tokens start with in the ledger.
const TOKENS: &str = "git_tool/";
/// How often a control plane node looks whether its logins still work.
const CHECK_AGAIN_AFTER: Duration = Duration::from_secs(60 * 60);

/// How long a token is kept for a tool that is still to be saved.
pub const TOKEN_WAITS_FOR_TOOL: Duration = Duration::from_secs(60 * 60);

/// What a chat's machine says about a Git request that it passes on.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GitRequest {
    pub chat: ChatId,
    /// The one in which the machine owns the chat.
    pub term: Term,
    pub session: Session,
    /// A person allowed it, or nobody has to.
    pub allowed: bool,
    /// A person was asked about it.
    pub asked: bool,
    /// Where several have the address. `None` is the first of them, also from a machine that
    /// knows no other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<GitToolId>,
}

/// A request that never left the chat's machine.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GitRefused {
    pub request: GitRequest,
    pub repository: String,
    pub wanted: messages::git::Request,
    pub outcome: Outcome,
}

pub enum GitAnswer {
    Known(git::Reply),
    /// The proxy of this machine has to find out.
    AskProxy(Command),
}

/// A request that may go to the Git server.
pub struct GitCall {
    pub login: Option<Secret>,
    /// What Git prints if the server refuses the request because it has no login.
    pub without_login: Option<String>,
    tool: GitToolId,
    used: Used,
    /// Those that are written down, and the branches and tags of each.
    actions: Vec<(i64, Vec<GitRef>)>,
}

pub struct GitTarget {
    pub tool: GitToolId,
    pub rules: GitRules,
    /// What people call the repository, such as `sam/harvest`.
    pub repository: String,
    /// What people named the tool, if they did.
    pub name: Option<String>,
    /// Its name, or else its server.
    pub called: String,
}

impl GitTarget {
    /// Also if a person has to be asked.
    pub fn may(&self, wanted: &GitUse) -> bool {
        let verdict = judge(self, wanted);
        !matches!(verdict, Verdict::Denied(_))
    }
}

/// What a Git server said last about a login.
pub(super) struct KnownLogin {
    token: Secret,
    state: ToolState,
    checked: Option<CheckedToken>,
    at: Instant,
}

impl Network {
    /// Asks one control plane node after another.
    pub async fn ask_about_git(&self, request: &git::Request) -> Answer<git::Reply> {
        self.place()?.ask_control_plane(GIT, request).await
    }

    /// Answers `caller`, the machine that asks, on a control plane node.
    pub async fn answer_git(&self, caller: &MachineId, request: git::Request) -> Answer<GitAnswer> {
        let place = self.place()?;
        let facts = place.facts()?;
        let rules = rules(&facts.settings);
        let may_change = || rules.may_change_settings(caller).map_err(not_allowed);
        match request {
            git::Request::ListTools => {
                let tools = place.git_tools(&facts).await?;
                Ok(GitAnswer::Known(git::Reply::Tools(tools)))
            }
            git::Request::CheckToken {
                forge,
                address,
                token,
            } => {
                may_change()?;
                check_address(&address)?;
                check_token(&token)?;
                let login = Login {
                    forge,
                    address,
                    token,
                };
                Ok(GitAnswer::AskProxy(Command::CheckToken(login)))
            }
            git::Request::ListRepositories(search) => {
                rules.may_open(search.group, caller).map_err(not_allowed)?;
                let tools = tools_in(&facts);
                let tool = tools.0.get(&search.tool).ok_or_else(no_such_tool)?;
                let called = || called(&tools, &names_in(&facts), search.tool);
                if tool.rules_of(search.group).fetch == Rule::Deny {
                    return Err(may_not_clone(&called()));
                }

                let login = login_of(&facts, search.tool, tool);
                let login = login.ok_or_else(|| no_token(&called()))?;
                let list = ListRepositories { login, search };
                Ok(GitAnswer::AskProxy(Command::ListRepositories(list)))
            }
            git::Request::ListActions(filter) => {
                let is_for_node = matches!(filter.pages, CallPages::Node { .. });
                if !(is_for_node && place.control_plane().contains(caller)) {
                    may_change()?;
                }

                let actions = match filter.pages.clone() {
                    CallPages::Node { .. } => place.git_actions_here(filter).await?,
                    CallPages::Network(before) => {
                        place.git_actions_of_network(&filter, before.as_ref()).await
                    }
                };
                Ok(GitAnswer::Known(actions))
            }
        }
    }

    /// The web addresses of all Git servers of the network, as this machine knows them.
    pub fn git_servers(&self) -> BTreeSet<String> {
        let Ok(place) = self.place() else {
            return BTreeSet::new();
        };
        let tools = place.told_git_tools().0.into_values();
        tools.map(|tool| tool.address).collect()
    }

    /// What Git writes in place of the start of an SSH address.
    pub fn git_ssh_addresses(&self) -> BTreeSet<(String, String)> {
        let Ok(place) = self.place() else {
            return BTreeSet::new();
        };
        let tools = place.told_git_tools().0.into_values();
        let addresses = tools.flat_map(|tool| {
            let ssh = tool.ssh_addresses.into_iter();
            ssh.map(move |ssh| (tool.address.clone(), ssh))
        });
        addresses.collect()
    }

    /// The tools at whose server this repository is, at least one, and what the group may do
    /// with each.
    pub fn git_targets(&self, group: Option<GroupId>, repository: &str) -> Answer<Vec<GitTarget>> {
        let place = self.place()?;
        targets(
            &place.told_git_tools(),
            &place.told_git_tool_names(),
            group,
            repository,
        )
    }

    /// Finds a control plane node that takes the request. The request itself follows on the
    /// stream.
    pub async fn open_git_request(&self, request: &GitRequest) -> Answer<ModelStream> {
        let name = match request.tool {
            Some(_) => CHOSEN_GIT_REQUEST,
            None => GIT_REQUEST,
        };
        self.open_on_control_plane(name, request).await
    }

    /// Whether that machine runs the chat, as far as this control plane node knows.
    pub fn may_request_git(&self, machine: &MachineId, request: &GitRequest) -> Answer<()> {
        let facts = self.place()?.facts()?;
        may_speak_for(&facts, machine, request.chat, request.term).map(drop)
    }

    /// Decides on a control plane node about a request that `machine` made for a chat, and
    /// writes down what it does. A refusal is written down too.
    pub async fn call_git(
        &self,
        machine: &MachineId,
        request: &GitRequest,
        question: &messages::git::Question,
    ) -> Answer<GitCall> {
        let place = self.place()?;
        let facts = place.facts()?;
        let group = may_speak_for(&facts, machine, request.chat, request.term)?;
        let tools = tools_in(&facts);
        let names = names_in(&facts);
        let target = find_tool(&tools, &names, group, &question.repository, request.tool)?;
        let tool = tools.0.get(&target.tool).ok_or_else(no_such_tool)?;
        let login = login_of(&facts, target.tool, tool).map(|it| it.token);
        let wanted = GitUse::of(&question.request);
        let goes_without_login = wanted == GitUse::Fetch && target.rules.fetch == Rule::Deny;
        let refused = match judge(&target, &wanted) {
            _ if goes_without_login => None,
            Verdict::Denied(reason) => Some((Outcome::Denied, reason)),
            Verdict::Ask { .. } if !request.allowed => {
                let reason = "A person has to allow this and was not asked. Try again";
                Some((Outcome::NotAnswered, reason.to_owned()))
            }
            _ if login.is_none() && wanted != GitUse::Fetch => {
                Some((Outcome::ServerFailed, no_token(&target.called).message))
            }
            _ => None,
        };
        let mut begun = begun(machine, request, group, &target, &question.request);
        let only_looks = question.request == messages::git::Request::ListForFetch;
        if only_looks && !request.asked && refused.is_none() {
            begun.clear();
        }

        let activity = place.git_activity().await?;
        let mut actions = Vec::new();
        for action in begun {
            let refs = action.refs.clone();
            let id = activity.begin(action).await;
            actions.push((id.map_err(|error| not_kept(&error))?, refs));
        }

        let call = GitCall {
            tool: target.tool,
            used: Used {
                group,
                address: question.repository.clone(),
                direction: wanted.direction(),
            },
            login: login.filter(|_| !goes_without_login),
            without_login: (!goes_without_login).then(|| no_token(&target.called).message),
            actions,
        };
        let Some((outcome, reason)) = refused else {
            return Ok(call);
        };
        for (action, _) in call.actions {
            let kept = activity.finish(action, outcome).await;
            kept.map_err(|error| not_kept(&error))?;
        }

        Err(refusal(ErrorReason::NotAllowed, reason))
    }

    /// Writes down how a request ended that [`Network::call_git`] let through.
    pub async fn end_git_call(&self, call: GitCall, ended: &Ended) -> Answer<()> {
        let place = self.place()?;
        let is_refused = matches!(
            ended,
            Ended::LoginRefused
                | Ended::Refused {
                    status: 401 | 403 | 404
                }
        );
        if is_refused && call.login.is_some() {
            place.refuse_git_choice(&call.used, call.tool)?;
        }

        if let Some(token) = call.login.filter(|_| *ended == Ended::LoginRefused) {
            self.keep_git_login(call.tool, token, Ok(Reply::LoginRefused));
        }

        let activity = place.git_activity().await?;
        for (action, refs) in call.actions {
            let outcome = match ended {
                Ended::Rejected(rejected) if !refs.iter().any(|it| rejected.contains(it)) => {
                    Outcome::Succeeded
                }
                ended => outcome_of(ended),
            };
            let kept = activity.finish(action, outcome).await;
            kept.map_err(|error| not_kept(&error))?;
        }

        Ok(())
    }

    /// Has a control plane node write down that a person did not allow a request.
    pub async fn note_refused_git(&self, refused: &GitRefused) -> Answer<()> {
        let place = self.place()?;
        if place.ledger.is_some() {
            return place.keep_refused_git(place.mesh.machine(), refused).await;
        }

        place.ask_control_plane(GIT_REFUSED, refused).await
    }

    /// The logins of this control plane node that nobody has checked for a while, or that
    /// changed since.
    pub fn unchecked_git_logins(&self) -> Vec<(GitToolId, Login)> {
        let Ok(place) = self.place() else {
            return Vec::new();
        };
        let Ok(facts) = place.facts() else {
            return Vec::new();
        };
        let known = place.git_logins();
        let tools = tools_in(&facts).0.into_iter();
        let unchecked = tools.filter_map(|(id, tool)| {
            let login = login_of(&facts, id, &tool)?;
            let is_known = known.get(&id).is_some_and(|known| {
                let is_unsure = matches!(known.state, ToolState::Unreachable(_));
                known.token == login.token && !is_unsure && known.at.elapsed() < CHECK_AGAIN_AFTER
            });
            (!is_known).then_some((id, login))
        });
        unchecked.collect()
    }

    pub fn keep_git_login(&self, tool: GitToolId, token: Secret, answer: Result<Reply>) {
        let Ok(place) = self.place() else {
            return;
        };
        let (state, checked) = match answer {
            Ok(Reply::TokenChecked(checked)) => (ToolState::SignedIn, Some(checked)),
            Ok(Reply::LoginRefused) => (ToolState::LoginExpired, None),
            Ok(Reply::Failed { reason }) => (ToolState::Unreachable(reason), None),
            Ok(_) | Err(_) => {
                let reason = "runtime_proxy does not answer".to_owned();
                (ToolState::Unreachable(reason), None)
            }
        };
        let mut logins = place.git_logins();
        let before = logins.remove(&tool).filter(|before| before.token == token);
        let state_before = before.as_ref().map(|before| before.state.clone());
        let has_changed = state_before.as_ref() != Some(&state);
        let known = KnownLogin {
            checked: checked.or_else(|| before.and_then(|before| before.checked)),
            token,
            state,
            at: Instant::now(),
        };
        logins.insert(tool, known);
        drop(logins);
        if has_changed {
            place.routing.server_changed();
        }
    }

    /// Forgets tokens whose tool was not saved within that time. The ledger's leader does.
    pub async fn forget_unused_tokens(&self, within: Duration) -> Answer<()> {
        let Ok(place) = self.place() else {
            return Ok(());
        };
        if !place.leads() {
            return Ok(());
        }

        let facts = place.facts()?;
        let of_git = tools_in(&facts).0.into_keys().map(token_name);
        let of_bao = bao::tools_in(&facts).0.into_keys().map(bao::token_name);
        let used: BTreeSet<_> = of_git.chain(of_bao).collect();
        let names = facts.secrets.keys();
        let unused = names.filter(|name| {
            let is_of_tool = [TOKENS, bao::TOKENS].iter().any(|it| name.starts_with(it));
            is_of_tool && !used.contains(*name)
        });
        let unused: Vec<_> = unused.collect();
        let due: Vec<_> = {
            let known = place.unused_tokens.lock();
            let mut known = known.unwrap_or_else(PoisonError::into_inner);
            known.retain(|name, _| unused.contains(&name));
            let due = unused.into_iter().filter(|name| {
                let since = known.entry((*name).clone()).or_insert_with(Instant::now);
                since.elapsed() >= within
            });
            due.collect()
        };
        for name in due {
            let token = facts.secrets.get(name).map(String::as_str);
            let forgotten = place.ledger()?.set_secret(name, token, None).await;
            forgotten.map_err(not_changed)?;
        }

        Ok(())
    }

    /// Returns what people call the repository, such as `sam/harvest`.
    pub fn may_clone(&self, group: Option<GroupId>, repository: &Repository) -> Answer<String> {
        let place = self.place()?;
        let (tools, names) = (place.told_git_tools(), place.told_git_tool_names());
        let tool = tools.0.get(&repository.tool).ok_or_else(no_such_tool)?;
        if name_of(&repository.address, &tool.address).is_none() {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                format!("Choose a repository of {}", tool.address),
            ));
        }

        let targets = targets(&tools, &names, group, &repository.address)?;
        let usable = targets.into_iter().find(|it| it.may(&GitUse::Fetch));
        let usable =
            usable.ok_or_else(|| may_not_clone(&called(&tools, &names, repository.tool)))?;
        Ok(usable.repository)
    }

    /// Refuses a machine that could not read the log of a chat with a repository.
    pub fn knows_repositories(&self, machine: &MachineId) -> Answer<()> {
        let place = self.place()?;
        if machine == place.mesh.machine() {
            return Ok(());
        }

        let name = self.name_of(machine);
        let problem = match place.routing.about(machine) {
            Some(about) if about.knows_repositories => return Ok(()),
            Some(_) => format!(
                "{name} needs Mycelium Runtime {} or newer for a chat with a repository. Update it first",
                place.routing.version()
            ),
            None => format!(
                "{name} has not said yet whether it can clone a repository. Try again once it is online"
            ),
        };
        Err(refusal(ErrorReason::Unavailable, problem))
    }
}

impl Place {
    fn told_git_tools(&self) -> GitTools {
        self.told_setting(&setting_id())
    }

    fn told_git_tool_names(&self) -> GitToolNames {
        self.told_setting(&names_id())
    }

    pub(super) fn told_setting<T: DeserializeOwned + Default>(&self, id: &SettingId) -> T {
        let told = self.told.borrow();
        let setting = told.settings.iter().find(|(setting, _)| setting == id);
        read_or_default(setting.map(|(_, value)| value))
    }

    fn git_logins(&self) -> StdMutexGuard<'_, BTreeMap<GitToolId, KnownLogin>> {
        let logins = self.git_logins.lock();
        logins.unwrap_or_else(PoisonError::into_inner)
    }

    async fn git_tools(&self, facts: &Facts) -> Answer<Vec<ToolStatus>> {
        let activity = self.git_activity().await?;
        let mut statuses = Vec::new();
        for (id, tool) in tools_in(facts).0 {
            let last_used = activity.last_used(id).await;
            let last_used_at = last_used.map_err(|error| not_kept(&error))?;
            let login = login_of(facts, id, &tool);
            let known = self.git_logins();
            let known = known.get(&id);
            let known =
                known.filter(|known| login.as_ref().is_some_and(|it| it.token == known.token));
            let checked = known.and_then(|known| known.checked.clone());
            let unknown = match login {
                Some(_) => ToolState::Checking,
                None => ToolState::NoToken,
            };
            statuses.push(ToolStatus {
                tool: id,
                state: known.map_or(unknown, |known| known.state.clone()),
                account: checked.as_ref().and_then(|it| it.account.clone()),
                expires_at: checked.as_ref().and_then(|it| it.expires_at),
                last_used_at,
                missing_permission: checked.and_then(|it| it.missing_permission),
            });
        }

        Ok(statuses)
    }

    pub(super) async fn keep_refused_git(
        &self,
        machine: &MachineId,
        refused: &GitRefused,
    ) -> Answer<()> {
        let facts = self.facts()?;
        let group = may_speak_for(&facts, machine, refused.request.chat, refused.request.term)?;
        let target = find_tool(
            &tools_in(&facts),
            &names_in(&facts),
            group,
            &refused.repository,
            refused.request.tool,
        )?;
        let activity = self.git_activity().await?;
        for begun in begun(machine, &refused.request, group, &target, &refused.wanted) {
            let kept = async {
                let action = activity.begin(begun).await?;
                activity.finish(action, refused.outcome).await
            };
            kept.await.map_err(|error| not_kept(&error))?;
        }

        Ok(())
    }

    pub(super) async fn git_activity(&self) -> Answer<&Activity> {
        let name = format!("git-actions-{}.db", self.mesh.machine());
        let path = self.file.with_file_name(name);
        let opened = self
            .git_activity
            .get_or_try_init(|| async move { Activity::open(&path).await });
        opened.await.map_err(|error| not_kept(&error))
    }

    async fn git_actions_here(&self, filter: ActionFilter) -> Answer<git::Reply> {
        let node = self.mesh.machine().clone();
        let limit = filter.limit;
        let listed = self.git_activity().await?.list(filter, node).await;
        let (actions, bao_actions) = listed.map_err(|error| not_kept(&error))?;
        let (actions, bao_actions) = newest(actions, bao_actions, limit);
        Ok(git::Reply::Actions {
            actions,
            bao_actions,
            missing: Vec::new(),
        })
    }

    /// Asks every control plane node, and names those that did not answer.
    async fn git_actions_of_network(
        &self,
        filter: &ActionFilter,
        before: Option<&CallPosition>,
    ) -> git::Reply {
        let asked = self.control_plane().into_iter().map(|node| async move {
            let filter = ActionFilter {
                pages: older_on_node(before, &node),
                ..filter.clone()
            };
            let answer = async {
                if node == *self.mesh.machine() {
                    return Some(self.git_actions_here(filter).await);
                }

                ask(&self.mesh, &node, GIT, &git::Request::ListActions(filter)).await
            };
            let answer = timeout(NODE_LISTS_CALLS_WITHIN, answer).await;
            (node, answer.ok().flatten())
        });
        let (mut found, mut found_bao) = (Vec::new(), Vec::new());
        let mut missing = Vec::new();
        for (node, answer) in join_all(asked).await {
            if let Some(Ok(git::Reply::Actions {
                actions,
                bao_actions,
                ..
            })) = answer
            {
                found.extend(actions);
                found_bao.extend(bao_actions);
            } else {
                missing.push(MissingCalls {
                    node,
                    reason: MissingReason::NotAnswered,
                });
            }
        }

        let (actions, bao_actions) = newest(found, found_bao, filter.limit);
        git::Reply::Actions {
            actions,
            bao_actions,
            missing,
        }
    }

    /// A tool that is about to be added can have its token first.
    pub(super) async fn set_git_token(&self, tool: GitToolId, token: Option<Secret>) -> Answer<()> {
        token.as_ref().map_or(Ok(()), check_token)?;
        let token = token.as_ref().map(Secret::expose);
        let name = token_name(tool);
        let set = self.ledger()?.set_secret(&name, None, token);
        set.await.map_err(not_changed)
    }
}

/// The newest of both kinds together, each kind with its newest first.
fn newest(
    mut actions: Vec<RecordedAction>,
    mut bao_actions: Vec<RecordedBao>,
    limit: u32,
) -> (Vec<RecordedAction>, Vec<RecordedBao>) {
    type Place<'a> = (Reverse<Timestamp>, &'a MachineId, Reverse<u64>);
    fn of_git(it: &RecordedAction) -> Place<'_> {
        (Reverse(it.at), &it.node, Reverse(it.id))
    }

    fn of_bao(it: &RecordedBao) -> Place<'_> {
        (Reverse(it.at), &it.node, Reverse(it.id))
    }

    actions.sort_by(|one, other| of_git(one).cmp(&of_git(other)));
    bao_actions.sort_by(|one, other| of_bao(one).cmp(&of_bao(other)));
    let limit = usize::try_from(limit.min(MOST_CALLS_AT_ONCE)).unwrap_or(usize::MAX);
    let (mut git, mut bao) = (0, 0);
    while git + bao < limit {
        match (actions.get(git), bao_actions.get(bao)) {
            (Some(one), Some(other)) if of_git(one) < of_bao(other) => git += 1,
            (_, Some(_)) => bao += 1,
            (Some(_), None) => git += 1,
            (None, None) => break,
        }
    }

    actions.truncate(git);
    bao_actions.truncate(bao);
    (actions, bao_actions)
}

pub(super) fn setting_id() -> SettingId {
    SettingId::Named(GIT_TOOLS.to_owned())
}

pub(super) fn names_id() -> SettingId {
    SettingId::Named(GIT_TOOL_NAMES.to_owned())
}

pub(super) fn token_name(tool: GitToolId) -> String {
    format!("{TOKENS}{tool}")
}

/// Adds to `changes` that the tools forget the rules of each group that is removed. If the
/// tools were not changed anyway, they are added to `based_on` too. Returns whether they were.
pub(super) fn remove_with_groups(
    facts: &Facts,
    changes: &mut SettingChanges,
    based_on: &mut SettingChanges,
) -> bool {
    let forget = |GitTools(tools): &mut GitTools, is_gone: &dyn Fn(&GroupId) -> bool| {
        for tool in tools.values_mut() {
            tool.rules.retain(|group, _| !is_gone(group));
        }
    };
    remove_groups_from(&setting_id(), forget, facts, changes, based_on)
}

/// The same for the tools in any setting. `forget` takes the rules of those groups out.
pub(super) fn remove_groups_from<T: Clone + Default + PartialEq + Serialize + DeserializeOwned>(
    setting: &SettingId,
    forget: impl Fn(&mut T, &dyn Fn(&GroupId) -> bool),
    facts: &Facts,
    changes: &mut SettingChanges,
    based_on: &mut SettingChanges,
) -> bool {
    let of_caller = changes.iter().rposition(|(id, _)| id == setting);
    let now = match of_caller {
        Some(at) => changes[at].1.clone(),
        None => facts.settings.get(setting).cloned(),
    };
    let before: T = read_or_default(now.as_ref());
    let mut tools = before.clone();
    forget(&mut tools, &|group| {
        let removed = (SettingId::Group(Some(*group)), None);
        changes.contains(&removed)
    });
    let Some(edited) = RawJson::of(&tools).ok().filter(|_| tools != before) else {
        return false;
    };
    match of_caller {
        Some(at) => changes[at].1 = Some(edited),
        None => {
            based_on.push((setting.clone(), now));
            changes.push((setting.clone(), Some(edited)));
        }
    }

    of_caller.is_none()
}

/// `None` if it is not at the server with this address, or has anything else in its address.
fn name_of(address: &str, server: &str) -> Option<String> {
    let url = Url::parse(address).ok()?;
    let path = address.strip_prefix(server)?.strip_prefix('/')?;
    let is_plain = url.path().strip_prefix('/') == Some(path) && !path.contains('%');
    let name = path.strip_suffix(".git").unwrap_or(path);
    let has_owner = name.contains('/') && name.split('/').all(|part| !part.is_empty());
    (is_plain && has_owner).then(|| name.to_owned())
}

pub(super) fn tools_in(facts: &Facts) -> GitTools {
    read_or_default(facts.settings.get(&setting_id()))
}

pub(super) fn names_in(facts: &Facts) -> GitToolNames {
    read_or_default(facts.settings.get(&names_id()))
}

/// What people call a tool of these: its name, or else its server.
fn called(tools: &GitTools, names: &GitToolNames, id: GitToolId) -> String {
    let mut called = tools.called(names, host_of);
    called.remove(&id).unwrap_or_default()
}

/// Empty if the setting is not there or cannot be read.
pub(super) fn read_or_default<T: DeserializeOwned + Default>(setting: Option<&RawJson>) -> T {
    setting
        .and_then(|setting| setting.read().ok())
        .unwrap_or_default()
}

/// Whether all of it can be in a header.
pub(super) fn is_token(token: &Secret) -> bool {
    let token = token.expose();
    !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic())
}

fn check_token(token: &Secret) -> Answer<()> {
    if is_token(token) {
        return Ok(());
    }

    Err(refusal(
        ErrorReason::InvalidRequest,
        "Enter the access token as the Git server shows it, without spaces",
    ))
}

fn login_of(facts: &Facts, id: GitToolId, tool: &GitTool) -> Option<Login> {
    let token = facts.secrets.get(&token_name(id))?;
    Some(Login {
        forge: tool.forge,
        address: tool.address.clone(),
        token: Secret::new(token),
    })
}

/// Fails unless this machine runs the chat, as far as this node knows. Returns its group.
pub(super) fn may_speak_for(
    facts: &Facts,
    machine: &MachineId,
    chat: ChatId,
    term: Term,
) -> Answer<Option<GroupId>> {
    let chat = owned_chat(facts, chat, term)?;
    let rules = rules(&facts.settings);
    let access = rules.identify(machine, &chat, term);
    access.map(|_| chat.group).map_err(not_allowed)
}

/// At least one.
fn targets(
    tools: &GitTools,
    names: &GitToolNames,
    group: Option<GroupId>,
    repository: &str,
) -> Answer<Vec<GitTarget>> {
    let found = tools.0.iter().filter_map(|(id, tool)| {
        let repository = name_of(repository, &tool.address)?;
        let called = called(tools, names, *id);
        Some(GitTarget {
            tool: *id,
            rules: tool.rules_of(group),
            repository,
            name: names.0.contains_key(id).then(|| called.clone()),
            called,
        })
    });
    let found: Vec<_> = found.collect();
    if found.is_empty() {
        return Err(no_such_tool());
    }

    Ok(found)
}

/// The chosen tool if it has the address, and without a choice the first that does.
fn find_tool(
    tools: &GitTools,
    names: &GitToolNames,
    group: Option<GroupId>,
    repository: &str,
    chosen: Option<GitToolId>,
) -> Answer<GitTarget> {
    let mut found = targets(tools, names, group, repository)?.into_iter();
    let found = found.find(|it| chosen.is_none_or(|chosen| it.tool == chosen));
    found.ok_or_else(no_such_tool)
}

/// What a request does, as people read it later. The first request of a push does nothing
/// yet.
fn begun(
    machine: &MachineId,
    request: &GitRequest,
    group: Option<GroupId>,
    target: &GitTarget,
    wanted: &messages::git::Request,
) -> Vec<Begun> {
    let actions = match wanted {
        messages::git::Request::ListForPush => Vec::new(),
        messages::git::Request::ListForFetch
        | messages::git::Request::Fetch { is_clone: false }
        | messages::git::Request::DownloadFiles(_) => vec![(Action::Fetch, Vec::new())],
        messages::git::Request::Fetch { is_clone: true } => vec![(Action::Clone, Vec::new())],
        messages::git::Request::UploadFiles { reference, .. } => {
            vec![(Action::Push, reference.iter().cloned().collect())]
        }
        messages::git::Request::Push(push) => {
            let is_deletion = |it: &&Change| it.kind == ChangeKind::Delete;
            let (deleted, pushed): (Vec<_>, Vec<_>) = push.changes.iter().partition(is_deletion);
            let kinds = [(Action::Push, pushed), (Action::Delete, deleted)];
            let kinds = kinds.into_iter().filter(|(_, changes)| !changes.is_empty());
            let named = kinds.map(|(action, changes)| {
                let refs = changes.into_iter().map(|it| it.reference.clone());
                (action, refs.collect())
            });
            named.collect()
        }
    };
    let actions = actions.into_iter().map(|(action, refs)| Begun {
        session: format!("{machine}/{}/{}", request.chat, request.session.0),
        chat: request.chat,
        group,
        worker: machine.clone(),
        tool: target.tool,
        tool_name: target.called.clone(),
        action,
        repository: target.repository.clone(),
        refs,
        asked: request.asked,
    });
    actions.collect()
}

pub(super) fn outcome_of(ended: &Ended) -> Outcome {
    match ended {
        Ended::Succeeded => Outcome::Succeeded,
        Ended::Rejected(_) | Ended::LoginRefused | Ended::Refused { .. } => Outcome::ToolFailed,
        Ended::Unreachable => Outcome::ServerFailed,
    }
}

fn host_of(tool: &GitTool) -> String {
    tool.host().to_owned()
}

fn no_such_tool() -> CommandError {
    refusal(
        ErrorReason::NotAllowed,
        "This repository is not at a Git server of the network",
    )
}

fn may_not_clone(tool: &str) -> CommandError {
    refusal(
        ErrorReason::NotAllowed,
        format!("This group may not clone from {tool}"),
    )
}

fn no_token(tool: &str) -> CommandError {
    refusal(
        ErrorReason::SignInNeeded,
        format!("{tool} has no access token. Add one on the Tools page"),
    )
}

pub(super) fn not_kept(error: &ActivityError) -> CommandError {
    let problem = format!("What chats did with Git and OpenBao cannot be read: {error}");
    refusal(ErrorReason::Internal, problem)
}

/// The address decides where a token is sent and what Git rewrites, so it is exactly the
/// start of a server's addresses.
pub(super) fn check(value: &RawJson) -> Answer<()> {
    let invalid = |reason: String| Err(refusal(ErrorReason::InvalidRequest, reason));
    check_readable::<GitTools>("The tools", value)?;
    let tools = value.read::<GitTools>().unwrap_or_default();
    for tool in tools.0.values() {
        check_address(&tool.address)?;
        if let Some(wrong) = tool.ssh_addresses.iter().find(|it| !is_ssh_start(it)) {
            return invalid(format!(
                "{wrong} is not the start of an SSH address, such as git@git.example.com:"
            ));
        }
    }

    Ok(())
}

/// A name whose tool is gone is fine: a machine that does not know names leaves it behind.
/// Upper and lower case are the same name.
pub(super) fn check_names(value: &RawJson) -> Answer<()> {
    check_readable::<GitToolNames>("The names of the tools", value)?;
    let GitToolNames(names) = value.read().unwrap_or_default();
    wrong_name(names.values()).map_or(Ok(()), |wrong| {
        Err(refusal(ErrorReason::InvalidRequest, wrong))
    })
}

/// What a person has to change about these names of tools.
pub(super) fn wrong_name<'a>(names: impl IntoIterator<Item = &'a String>) -> Option<String> {
    let mut known = BTreeSet::new();
    names.into_iter().find_map(|name| {
        if name.trim().is_empty() {
            return Some("Enter a name for the tool".to_owned());
        }

        if name.chars().count() > LONGEST_TOOL_NAME {
            return Some(format!(
                "Enter a name for the tool of at most {LONGEST_TOOL_NAME} characters"
            ));
        }

        let is_taken = !known.insert(name.trim().to_lowercase());
        is_taken.then(|| format!("There is already a tool called {name}. Enter another name"))
    })
}

/// Whether it is a whole server, without a path, a login or anything that is not written in
/// the usual way.
pub(super) fn is_server_address(address: &str) -> bool {
    let url = Url::parse(address);
    url.is_ok_and(|url| url.scheme() == "https" && url.origin().ascii_serialization() == *address)
}

fn check_address(address: &str) -> Answer<()> {
    if is_server_address(address) {
        return Ok(());
    }

    Err(refusal(
        ErrorReason::InvalidRequest,
        format!(
            "{address} is not the address of a Git server. Enter one such as https://git.example.com"
        ),
    ))
}

/// `ssh://git@git.example.com:2222/` or `git@git.example.com:`.
fn is_ssh_start(address: &str) -> bool {
    let is_plain = address.bytes().all(|byte| byte.is_ascii_graphic());
    let is_url = Url::parse(address).is_ok_and(|url| {
        url.scheme() == "ssh" && url.has_host() && url.path() == "/" && address.ends_with('/')
    });
    let is_short = address
        .strip_suffix(':')
        .and_then(|address| address.split_once('@'))
        .is_some_and(|(user, host)| {
            let is_name = |part: &str| !part.is_empty() && !part.contains(['/', ':', '@']);
            is_name(user) && is_name(host)
        });
    is_plain && (is_url || is_short)
}

/// Whether every tool that stays keeps its server, so that no token goes to another one.
pub(super) fn keep_their_servers(before: &Facts, after: &Facts) -> bool {
    let after = tools_in(after);
    tools_in(before).0.iter().all(|(id, was)| {
        let is = after.0.get(id);
        is.is_none_or(|is| (is.forge, &is.address) == (was.forge, &was.address))
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use runtime_protocol::git::{Forge, PushRule};
    use serde_json::json;

    use super::*;
    use crate::network::tools::tests::open;

    async fn network() -> (Network, tempfile::TempDir) {
        let (network, folder) = open().await;
        network.create("atlas".to_owned()).await.unwrap();
        (network, folder)
    }

    async fn save(network: &Network, tools: GitTools) {
        let changes = vec![(setting_id(), Some(RawJson::of(&tools).unwrap()))];
        network.change_settings(changes, Vec::new()).await.unwrap();
    }

    fn tool(groups: impl IntoIterator<Item = GroupId>) -> GitTool {
        let rules = GitRules {
            push: PushRule::Ask,
            ..GitRules::DENY
        };
        GitTool {
            forge: Forge::GitLab,
            address: "https://git.example.com".to_owned(),
            ssh_addresses: BTreeSet::new(),
            rules: groups.into_iter().map(|group| (group, rules)).collect(),
            no_group_rules: rules,
        }
    }

    #[tokio::test]
    async fn a_token_that_no_tool_used_in_time_is_forgotten() {
        let (network, _folder) = network().await;
        let [used, unused] = [GitToolId::generate(), GitToolId::generate()];
        for tool in [used, unused] {
            let token = Some(Secret::new("made-up-token"));
            let entered = SecretChange::GitTool { tool, token };
            network.set_secret(entered).await.unwrap();
        }

        save(&network, GitTools([(used, tool([]))].into())).await;
        let kept = || {
            let facts = network.place().unwrap().facts().unwrap();
            let names = facts.secrets.keys();
            let tokens = names.filter(|name| name.starts_with(TOKENS));
            tokens.cloned().collect::<BTreeSet<_>>()
        };

        let soon = network.forget_unused_tokens(TOKEN_WAITS_FOR_TOOL);
        soon.await.unwrap();
        assert_eq!(kept(), [used, unused].map(token_name).into());
        let later = network.forget_unused_tokens(Duration::ZERO);
        later.await.unwrap();
        assert_eq!(kept(), [token_name(used)].into());
    }

    #[tokio::test]
    async fn the_rules_of_a_deleted_group_go_from_every_tool() {
        let (network, _folder) = network().await;
        let [stays, goes] = [GroupId::generate(), GroupId::generate()];
        let id = GitToolId::generate();
        save(&network, GitTools([(id, tool([stays, goes]))].into())).await;

        let deleted = vec![(SettingId::Group(Some(goes)), None)];
        network.change_settings(deleted, Vec::new()).await.unwrap();

        let place = network.place().unwrap();
        assert_eq!(tools_in(&place.facts().unwrap()).0[&id], tool([stays]));
    }

    #[test]
    fn a_request_that_names_no_tool_means_the_first_one_as_on_an_older_machine() {
        let [first, second] = [GitToolId::generate(), GitToolId::generate()];
        let tools = GitTools([first, second].map(|id| (id, tool([]))).into());
        let older = json!({
            "chat": ChatId::generate(),
            "term": 1,
            "session": "made-up",
            "allowed": true,
            "asked": false,
        });
        let request: GitRequest = serde_json::from_value(older.clone()).unwrap();
        assert_eq!(serde_json::to_value(&request).unwrap(), older);

        let repository = "https://git.example.com/sam/harvest";
        let names = GitToolNames::default();
        let found = |chosen| {
            let found = find_tool(&tools, &names, None, repository, chosen);
            found.map(|it| it.tool)
        };
        assert_eq!(found(request.tool), Ok(first));
        assert_eq!(found(Some(second)), Ok(second));
        assert!(found(Some(GitToolId::generate())).is_err());
    }
}
