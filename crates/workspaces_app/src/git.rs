//! What the window knows about the Git repository in a chat's folder, and what it
//! asks of it. A change shows at once, and is taken back if it could not be made.

use std::mem;

use gpui_kit::{component::input::TextareaState, *};
use runtime_protocol::id::ChatId;
use workspaces_protocol::git::{
    Branch, ChangedFile, Commit, CommitSummary, FileDiff, HistoryOf, Hunk, OutOfReach, PullRequest,
    Reply, Repository, Request, Side, StackBranch, State,
};

use crate::{
    branch_menu::BranchMenu,
    code::{Code, Rows},
    header::show_failure,
    reach::Reach,
    servers::{ODD_ANSWER, SLOW},
};

const COMMITS: u32 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Changes,
    History,
    Graph,
    Stack,
}

/// What the window opens in place of the chat.
#[derive(Clone, Debug)]
pub enum Open {
    Changes,
    /// The diff of the file that was pressed, on a phone.
    File,
    Commit(CommitSummary),
}

/// The part of the last request that needed a server was not done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocked {
    pub server: String,
    pub why: OutOfReach,
    /// It was the last reading of the pull requests.
    of_reading: bool,
}

pub struct Git {
    pub(crate) reach: Reach,
    pub(crate) chat: ChatId,
    pub(crate) state: Option<State>,
    /// Why the state could not be read.
    pub(crate) problem: Option<String>,
    pub(crate) look: Look,
    pub(crate) shown: Option<Shown>,
    pub(crate) commits: Option<Commits>,
    pub(crate) stack: Option<Vec<StackBranch>>,
    /// `None` until the server has said which there are, and if it has none.
    pub(crate) pull_requests: Option<Vec<PullRequest>>,
    /// Why they could not be read.
    pub(crate) pull_problem: Option<String>,
    /// The branch that a pull request is being opened for.
    pub(crate) proposing: Option<String>,
    /// Whether the server has yet to answer that.
    awaits_proposal: bool,
    /// Goes up with every time they are read.
    pull_turn: u64,
    pub(crate) branches: Option<Vec<Branch>>,
    pub(crate) message: Entity<TextareaState>,
    pub(crate) message_problem: Option<&'static str>,
    pub(crate) signs_off: bool,
    pub(crate) skips_hooks: bool,
    pub(crate) blocked: Option<Blocked>,
    pub(crate) branch_menu: Entity<BranchMenu>,
    /// What takes long now.
    pub(crate) doing: Option<&'static str>,
    changing: usize,
    /// Goes up with every request, so that an older answer replaces nothing.
    turn: u64,
    must_read: bool,
}

/// The file whose diff shows.
pub(crate) struct Shown {
    pub path: String,
    pub side: Side,
    pub diff: Option<(FileDiff, Code)>,
    pub problem: Option<String>,
}

pub(crate) struct Commits {
    pub of: HistoryOf,
    pub list: Vec<CommitSummary>,
    pub has_more: bool,
}

impl EventEmitter<Open> for Git {}

impl Git {
    pub fn new(reach: Reach, chat: ChatId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Commit message")
                .auto_grow(1, 6)
        });
        let git = cx.weak_entity();
        let branch_menu = cx.new(|cx| BranchMenu::new(git, reach.clone(), window, cx));
        cx.observe(&branch_menu, |_, _, cx| cx.notify()).detach();
        let mut this = Self {
            reach,
            chat,
            state: None,
            problem: None,
            look: Look::Changes,
            shown: None,
            commits: None,
            stack: None,
            pull_requests: None,
            pull_problem: None,
            proposing: None,
            awaits_proposal: false,
            pull_turn: 0,
            branches: None,
            message,
            message_problem: None,
            signs_off: false,
            skips_hooks: false,
            blocked: None,
            branch_menu,
            doing: None,
            changing: 0,
            turn: 0,
            must_read: false,
        };
        this.read(cx);
        this
    }

    pub(crate) fn repository(&self) -> Option<&Repository> {
        match self.state.as_ref()? {
            State::Repository(repository) => Some(repository),
            State::NoRepository => None,
        }
    }

    /// Reads everything that shows again.
    pub fn read(&mut self, cx: &mut Context<Self>) {
        if self.changing > 0 {
            self.must_read = true;
            return;
        }

        self.turn += 1;
        let turn = self.turn;
        let answer = self.reach.git(self.chat, Request::Read, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.turn != turn {
                    return;
                }

                match answer {
                    Ok(Reply::State(state)) => this.take(state, cx),
                    Ok(_) => this.problem = Some(ODD_ANSWER.to_owned()),
                    Err(message) => this.problem = Some(message),
                }

                cx.notify();
            });
        })
        .detach();
    }

    fn take(&mut self, state: State, cx: &mut Context<Self>) {
        self.problem = None;
        self.state = Some(state);
        self.follow_shown(cx);
        self.read_look(cx);
    }

    /// Keeps the shown file, also when it was staged, or else shows the first one.
    fn follow_shown(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.repository() else {
            self.shown = None;
            return;
        };

        let has = |path: &str, side: Side| {
            let mut files = files(repository, side).iter();
            files.any(|file| file.path == path)
        };
        let shown = self.shown.as_ref();
        let kept = shown.and_then(|Shown { path, side, .. }| {
            let sides = [*side, other(*side)];
            let side = sides.into_iter().find(|side| has(path, *side))?;
            Some((path.clone(), side))
        });
        let first = |side: Side| {
            let file = files(repository, side).first()?;
            Some((file.path.clone(), side))
        };
        let next = kept
            .or_else(|| first(Side::Staged))
            .or_else(|| first(Side::Unstaged));
        match next {
            Some((path, side)) => self.show(path, side, cx),
            None => self.shown = None,
        }
    }

    /// Shows the diff of a file. What was read of it before stays until the new one
    /// is there.
    pub fn show(&mut self, path: String, side: Side, cx: &mut Context<Self>) {
        let is_same = |shown: &Shown| shown.path == path && shown.side == side;
        if !self.shown.as_ref().is_some_and(is_same) {
            self.shown = Some(Shown {
                path: path.clone(),
                side,
                diff: None,
                problem: None,
            });
            cx.notify();
        }

        let request = Request::Diff {
            path: path.clone(),
            side,
        };
        let answer = self.reach.git(self.chat, request, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                let shown = this.shown.as_mut();
                let Some(shown) = shown.filter(|shown| shown.path == path && shown.side == side)
                else {
                    return;
                };

                match answer {
                    Ok(Reply::Diff(diff)) => shown.take(diff),
                    Ok(_) => shown.problem = Some(ODD_ANSWER.to_owned()),
                    Err(message) => shown.problem = Some(message),
                }

                cx.notify();
            });
        })
        .detach();
    }

    pub fn look_at(&mut self, look: Look, cx: &mut Context<Self>) {
        self.look = look;
        self.read_look(cx);
        if look == Look::Stack {
            self.read_pull_requests(cx);
        }

        cx.notify();
    }

    fn read_look(&mut self, cx: &mut Context<Self>) {
        match self.look {
            Look::Changes => {}
            Look::History => self.read_commits(HistoryOf::CurrentBranch, false, cx),
            Look::Graph => self.read_commits(HistoryOf::AllBranches, false, cx),
            Look::Stack => self.read_stack(cx),
        }
    }

    /// Reads the list again, or what comes after it.
    pub(crate) fn read_commits(&mut self, of: HistoryOf, more: bool, cx: &mut Context<Self>) {
        let known = self.commits.as_ref().filter(|commits| commits.of == of);
        let count = known.map_or(0, |commits| commits.list.len());
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        let (skip, limit) = if more {
            (count, COMMITS)
        } else {
            (0, count.max(COMMITS))
        };
        let request = Request::History { of, skip, limit };
        let answer = self.reach.git(self.chat, request, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                match answer {
                    Ok(Reply::Commits { commits, has_more }) => {
                        let known = this.commits.take().filter(|known| known.of == of && more);
                        let mut list = known.map_or_else(Vec::new, |known| known.list);
                        list.truncate(skip.try_into().unwrap_or(usize::MAX));
                        list.extend(commits);
                        this.commits = Some(Commits { of, list, has_more });
                    }
                    Ok(_) => this.problem = Some(ODD_ANSWER.to_owned()),
                    Err(message) => this.problem = Some(message),
                }

                cx.notify();
            });
        })
        .detach();
    }

    fn read_stack(&mut self, cx: &mut Context<Self>) {
        let answer = self.reach.git(self.chat, Request::Stack, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                match answer {
                    Ok(Reply::Stack(stack)) => this.stack = Some(stack),
                    Ok(_) => this.problem = Some(ODD_ANSWER.to_owned()),
                    Err(message) => this.problem = Some(message),
                }

                cx.notify();
            });
        })
        .detach();
    }

    /// Asks the server, so it is not done each time that something in the folder
    /// changes.
    fn read_pull_requests(&mut self, cx: &mut Context<Self>) {
        self.pull_turn += 1;
        let turn = self.pull_turn;
        let answer = self.reach.git(self.chat, Request::PullRequests, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.pull_turn != turn {
                    return;
                }

                this.pull_problem = None;
                if !this.awaits_proposal {
                    this.proposing = None;
                }

                this.blocked.take_if(|blocked| blocked.of_reading);
                match answer {
                    Ok(Reply::PullRequests(known)) => this.pull_requests = known,
                    Ok(Reply::OutOfReach { server, why }) => {
                        this.blocked = Some(Blocked {
                            server,
                            why,
                            of_reading: true,
                        });
                    }
                    Ok(_) => this.pull_problem = Some(ODD_ANSWER.to_owned()),
                    Err(message) => this.pull_problem = Some(message),
                }

                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn read_branches(&mut self, cx: &mut Context<Self>) {
        let answer = self.reach.git(self.chat, Request::Branches, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                match answer {
                    Ok(Reply::Branches(branches)) => this.branches = Some(branches),
                    Ok(_) => this.problem = Some(ODD_ANSWER.to_owned()),
                    Err(message) => this.problem = Some(message),
                }

                cx.notify();
            });
        })
        .detach();
    }

    /// Commits what is staged, with the message that the person wrote.
    pub fn commit(&mut self, amend: bool, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.message.read(cx).value().trim().to_owned();
        let has_staged = self
            .repository()
            .is_some_and(|repository| !repository.staged.is_empty());
        self.message_problem = match (message.is_empty(), amend, has_staged) {
            (_, false, false) => Some("Choose the files to commit"),
            (true, false, true) => Some("Enter a commit message"),
            _ => None,
        };
        if self.message_problem.is_some() {
            cx.notify();
            return;
        }

        self.message
            .update(cx, |input, cx| input.set_value("", window, cx));
        let commit = Commit {
            message,
            amend,
            sign_off: self.signs_off,
            skip_hooks: self.skips_hooks,
            push,
        };
        self.change(Request::Commit(commit), window, cx);
    }

    /// Takes back the last commit, and offers its title as the next message.
    pub fn undo_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self
            .repository()
            .and_then(|repository| repository.last_commit.clone());
        self.offer_message(&title.unwrap_or_default(), window, cx);
        self.change(Request::UndoCommit, window, cx);
    }

    /// Nothing that the person wrote is replaced.
    fn offer_message(&mut self, message: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.message.update(cx, |input, cx| {
            if input.value().is_empty() {
                input.set_value(message.to_owned(), window, cx);
            }
        });
    }

    /// Moves one hunk of the shown diff to the other side.
    pub fn move_hunk(&mut self, hunk: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = &self.shown else {
            return;
        };
        let hunk = shown
            .diff
            .as_ref()
            .and_then(|(diff, _)| diff.hunks.get(hunk));
        let Some(hunk) = hunk.cloned() else {
            return;
        };

        let request = Request::MoveHunk {
            path: shown.path.clone(),
            side: shown.side,
            hunk,
        };
        self.change(request, window, cx);
    }

    /// For the requests that are answered with a new state.
    pub fn change(&mut self, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        self.blocked = None;
        self.message_problem = None;
        self.foresee(&request);
        self.changing += 1;
        self.turn += 1;
        let turn = self.turn;
        let doing = doing(&request);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW).await;
            let _ = this.update(cx, |this, cx| {
                if this.changing > 0 && this.turn == turn {
                    this.doing = Some(doing);
                    cx.notify();
                }
            });
        })
        .detach();

        let answer = self.reach.git(self.chat, request.clone(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.changed(request, answer, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn changed(
        &mut self,
        request: Request,
        answer: Result<Reply, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.changing -= 1;
        let is_last = self.changing == 0;
        let is_done = matches!(answer, Ok(Reply::State(_)));
        let is_about_stack = matches!(
            request,
            Request::Propose { .. }
                | Request::Switch { .. }
                | Request::CreateBranch { .. }
                | Request::Fetch
        );
        let is_proposal = matches!(request, Request::Propose { .. });
        if is_proposal {
            self.awaits_proposal = false;
        }

        if is_done && is_about_stack && self.look == Look::Stack {
            self.read_pull_requests(cx);
        } else if is_proposal {
            self.proposing = None;
        }

        match answer {
            Ok(Reply::State(state)) => {
                if is_last && !self.must_read {
                    self.take(state, cx);
                }
            }
            Ok(Reply::OutOfReach { server, why }) => {
                self.blocked = Some(Blocked {
                    server,
                    why,
                    of_reading: false,
                });
                self.must_read = true;
            }
            Ok(_) => self.refused(request, ODD_ANSWER.to_owned(), window, cx),
            Err(message) => self.refused(request, message, window, cx),
        }

        if is_last {
            self.doing = None;
            if mem::take(&mut self.must_read) {
                self.read(cx);
            }
        }

        cx.notify();
    }

    fn refused(
        &mut self,
        request: Request,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.must_read = true;
        if let Request::Commit(commit) = &request {
            self.offer_message(&commit.message, window, cx);
        }

        let this = cx.weak_entity();
        let title = failure(&request);
        let again = move |window: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                if let Request::Commit(commit) = &request {
                    let written = this.message.read(cx).value();
                    if written.trim() == commit.message {
                        this.message
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                }

                this.change(request.clone(), window, cx);
            });
        };
        show_failure(title, message, again, window, cx);
    }

    /// Shows what the request will do.
    fn foresee(&mut self, request: &Request) {
        if let Request::MoveHunk { hunk, .. } = request
            && let Some(shown) = &mut self.shown
        {
            shown.leave_out(hunk);
        }

        if matches!(request, Request::SyncStack) {
            for branch in self.stack.iter_mut().flatten() {
                branch.needs_sync = false;
            }
        }

        if let Request::Propose { branch } = request {
            self.proposing = Some(branch.clone());
            self.awaits_proposal = true;
        }

        if let Some(State::Repository(repository)) = &mut self.state {
            foresee(repository, request);
        }
    }
}

impl Shown {
    fn take(&mut self, diff: FileDiff) {
        self.problem = None;
        let is_known = self.diff.as_ref().is_some_and(|(known, _)| *known == diff);
        if !is_known {
            let code = Code::new(Rows::default().hunks(&diff, &[], true));
            self.diff = Some((diff, code));
        }
    }

    fn leave_out(&mut self, hunk: &Hunk) {
        if let Some((mut diff, _)) = self.diff.take() {
            diff.hunks.retain(|known| known != hunk);
            self.take(diff);
        }
    }
}

fn foresee(repository: &mut Repository, request: &Request) {
    match request {
        Request::Stage { paths } => {
            move_files(&mut repository.unstaged, &mut repository.staged, |file| {
                paths.contains(&file.path)
            });
        }
        Request::StageAll => {
            move_files(&mut repository.unstaged, &mut repository.staged, |_| true);
        }
        Request::Unstage { paths } => {
            move_files(&mut repository.staged, &mut repository.unstaged, |file| {
                paths.contains(&file.path)
            });
        }
        Request::Discard { paths } => {
            repository
                .unstaged
                .retain(|file| !paths.contains(&file.path));
        }
        Request::Commit(commit) => {
            repository.staged.clear();
            if let Some(title) = commit.message.lines().next() {
                repository.last_commit = Some(title.to_owned());
            }

            repository.can_undo = !commit.push;
            if commit.push {
                repository.ahead = 0;
            } else if !commit.amend && repository.upstream.is_some() {
                repository.ahead += 1;
            }
        }
        Request::UndoCommit => {
            repository.can_undo = false;
            repository.last_commit = None;
            repository.ahead = repository.ahead.saturating_sub(1);
        }
        Request::Pull { .. } => repository.behind = 0,
        Request::Push { .. } => repository.ahead = 0,
        Request::Switch { branch } | Request::CreateBranch { name: branch } => {
            repository.branch = Some(branch.clone());
            (repository.ahead, repository.behind) = (0, 0);
        }
        _ => {}
    }
}

fn move_files(
    from: &mut Vec<ChangedFile>,
    to: &mut Vec<ChangedFile>,
    is_moved: impl Fn(&ChangedFile) -> bool,
) {
    for file in from.extract_if(.., |file| is_moved(file)) {
        match to.iter_mut().find(|known| known.path == file.path) {
            Some(known) => {
                known.added = known.added.zip(file.added).map(|(a, b)| a + b);
                known.removed = known.removed.zip(file.removed).map(|(a, b)| a + b);
            }
            None => to.push(file),
        }
    }

    to.sort_by(|a, b| a.path.cmp(&b.path));
}

pub(crate) fn files(repository: &Repository, side: Side) -> &[ChangedFile] {
    match side {
        Side::Staged => &repository.staged,
        Side::Unstaged => &repository.unstaged,
    }
}

fn other(side: Side) -> Side {
    match side {
        Side::Staged => Side::Unstaged,
        Side::Unstaged => Side::Staged,
    }
}

fn doing(request: &Request) -> &'static str {
    match request {
        Request::Commit(Commit { push: false, .. }) => "Committing",
        Request::Commit(_) | Request::Push { .. } => "Pushing",
        Request::Fetch => "Fetching",
        Request::Pull { .. } => "Pulling",
        Request::Switch { .. } | Request::CreateBranch { .. } => "Switching",
        Request::SyncStack => "Syncing the stack",
        Request::Propose { .. } => "Opening the pull request",
        _ => "Saving",
    }
}

fn failure(request: &Request) -> &'static str {
    match request {
        Request::Stage { .. } | Request::StageAll => "The changes were not staged",
        Request::Unstage { .. } => "The changes were not unstaged",
        Request::MoveHunk {
            side: Side::Unstaged,
            ..
        } => "The lines were not staged",
        Request::MoveHunk { .. } => "The lines were not unstaged",
        Request::Discard { .. } => "The changes were not discarded",
        Request::Commit(_) => "The commit was not made",
        Request::UndoCommit => "The commit was not taken back",
        Request::Fetch => "Nothing was fetched",
        Request::Pull { .. } => "Nothing was pulled",
        Request::Push { .. } => "Nothing was pushed",
        Request::Switch { .. } => "The branch was not switched",
        Request::CreateBranch { .. } => "The branch was not created",
        Request::SyncStack => "The stack was not synced",
        Request::Propose { .. } => "The pull request was not opened",
        _ => "Git did not answer",
    }
}
