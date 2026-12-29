//! What a window asks of the Git repository in a chat's folder.

use runtime_protocol::id::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Answered by [`Reply::State`].
    Read,
    /// Answered by [`Reply::Diff`].
    Diff {
        path: String,
        side: Side,
    },
    /// The whole change of a walkthrough, answered by [`Reply::Diffs`].
    DiffAll(crate::record::WalkthroughScope),
    /// Answered by [`Reply::Commits`].
    History {
        of: HistoryOf,
        skip: u32,
        limit: u32,
    },
    /// Answered by [`Reply::Diffs`].
    ShowCommit {
        commit: String,
    },
    /// Answered by [`Reply::Branches`].
    Branches,
    /// Answered by [`Reply::Stack`].
    Stack,
    /// Asks the server about the branches of the stack. Answered by
    /// [`Reply::PullRequests`].
    PullRequests,
    /// Everything from here is answered by [`Reply::State`].
    Stage {
        paths: Vec<String>,
    },
    StageAll,
    Unstage {
        paths: Vec<String>,
    },
    /// One hunk of the file's diff on that side. Refused if the file has changed
    /// since the diff was read.
    MoveHunk {
        path: String,
        side: Side,
        hunk: Hunk,
    },
    Discard {
        paths: Vec<String>,
    },
    Commit(Commit),
    /// Takes back the last commit and keeps its changes staged.
    UndoCommit,
    Fetch,
    Pull {
        rebase: bool,
    },
    Push {
        force: bool,
    },
    Switch {
        branch: String,
    },
    CreateBranch {
        name: String,
    },
    /// Brings every branch of the stack onto the one below it.
    SyncStack,
    /// Pushes the branch if it has to, and opens a pull request onto the one below
    /// it in the stack.
    Propose {
        branch: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// Between the last commit and what is staged.
    Staged,
    /// Between what is staged and the folder.
    Unstaged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryOf {
    CurrentBranch,
    /// For the graph.
    AllBranches,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub message: String,
    pub amend: bool,
    pub sign_off: bool,
    pub skip_hooks: bool,
    pub push: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    State(State),
    Diff(FileDiff),
    Diffs(Vec<FileDiff>),
    Commits {
        commits: Vec<CommitSummary>,
        has_more: bool,
    },
    Branches(Vec<Branch>),
    /// The top branch first, and the main branch last.
    Stack(Vec<StackBranch>),
    /// The newest one of each branch that has any. `None` if the server has no pull
    /// requests.
    PullRequests(Option<Vec<PullRequest>>),
    /// The part of the request that needs the server was not done. Everything
    /// before it was.
    OutOfReach {
        /// Its name, such as `git.example.com`.
        server: String,
        why: OutOfReach,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutOfReach {
    /// The policy of the chat refuses it, or the person did when they were asked.
    Refused,
    /// The server wants a login, and Git has none in this chat.
    NoLogin,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The folder is not in a repository.
    NoRepository,
    Repository(Repository),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    /// `None` while no branch is checked out.
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub staged: Vec<ChangedFile>,
    pub unstaged: Vec<ChangedFile>,
    /// The first line of the last commit's message. `None` before the first one.
    pub last_commit: Option<String>,
    /// The last commit is on no server yet, so it can be taken back.
    pub can_undo: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    /// Set if it was renamed.
    pub old_path: Option<String>,
    pub change: FileChange,
    /// `None` for a file that is not text.
    pub added: Option<u32>,
    pub removed: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    Added,
    Changed,
    Deleted,
    Renamed,
    /// Both sides of a merge changed it.
    Conflicted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub hunks: Vec<Hunk>,
    /// There is more than is shown.
    pub is_cut: bool,
    pub is_binary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub kind: LineKind,
    pub text: String,
    /// The file ends here without a line end.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ends_file: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Same,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitSummary {
    pub id: String,
    pub parents: Vec<String>,
    pub title: String,
    pub author: String,
    /// The author is who the repository commits as.
    pub is_own: bool,
    pub at: Timestamp,
    /// The branches and tags that point to it.
    pub refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
    pub name: String,
    /// On the server, and not on this machine.
    pub is_remote: bool,
    pub is_current: bool,
    pub at: Timestamp,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackBranch {
    pub name: String,
    pub is_current: bool,
    pub is_main: bool,
    pub is_pushed: bool,
    /// It lacks commits of the branch below it.
    pub needs_sync: bool,
}

/// GitLab calls it a merge request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub branch: String,
    pub number: u64,
    pub state: PullRequestState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestState {
    Draft,
    Open,
    Merged,
    Closed,
}
