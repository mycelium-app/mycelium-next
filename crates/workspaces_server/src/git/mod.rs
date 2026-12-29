//! The Git repository in a chat's folder, through the `git` program.

mod change;
mod forge;
mod parse;
mod read;
mod remote;
mod run;
mod stack;

use std::io;

use workspaces_protocol::git::{OutOfReach, Reply, Request, State};

pub use run::{Git, Prepare, Turns};

/// For a person to read.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("Git could not start: {0}")]
    NotPrepared(String),
    #[error("Git could not start: {0}")]
    NotStarted(#[from] io::Error),
    #[error("Git took too long and was stopped")]
    TooSlow,
    #[error("{0}")]
    Refused(String),
    #[error("This chat cannot reach {server}")]
    OutOfReach { server: String, why: OutOfReach },
    #[error("This file has changed. Look at it again, then choose the lines")]
    FileChanged,
    #[error("No branch is checked out. Switch to one first")]
    NoBranch,
    #[error("This repository has no server to push to")]
    NoServer,
    #[error("This branch is on no server yet. Push it first")]
    NoUpstream,
    #[error("Commit or discard your changes first")]
    Uncommitted,
    #[error("A merge is not finished. Finish or cancel it first")]
    Merging,
    #[error("The changes of the server conflict with yours. Nothing was changed")]
    Conflict,
    #[error("The changes of {0} conflict with the branch below it. That branch was left as it was")]
    StackConflict(String),
    #[error("Enter a commit message")]
    NoMessage,
    #[error("Install {0} on the machine of this chat to see and open pull requests")]
    NoProgram(&'static str),
    #[error("This server has no pull requests that Workspaces can open")]
    NoForge,
    #[error("{0} is not in this stack")]
    NotInStack(String),
    #[error("{0} has no commits of its own yet. Commit something to it first")]
    NothingToPropose(String),
    #[error("Propose {0} first. This branch builds on it, and the server does not have it")]
    ParentNotPushed(String),
    #[error("The answer of {0} could not be read")]
    OddAnswer(&'static str),
}

impl Git {
    /// Changes wait for each other. Reading, and waiting for a server, stop none.
    pub async fn answer(&self, request: Request) -> Result<Reply, GitError> {
        match self.do_request(request).await {
            Err(GitError::OutOfReach { server, why }) => Ok(Reply::OutOfReach { server, why }),
            answer => answer,
        }
    }

    async fn do_request(&self, request: Request) -> Result<Reply, GitError> {
        match request {
            Request::Read => {}
            Request::Diff { path, side } => return Ok(Reply::Diff(self.diff(&path, side).await?)),
            Request::DiffAll(scope) => return Ok(Reply::Diffs(self.diff_all(&scope).await?)),
            Request::ShowCommit { commit } => {
                return Ok(Reply::Diffs(self.show_commit(&commit).await?));
            }
            Request::History { of, skip, limit } => return self.history(of, skip, limit).await,
            Request::Branches => return Ok(Reply::Branches(self.branches().await?)),
            Request::Stack => return Ok(Reply::Stack(self.stack().await?)),
            Request::PullRequests => return Ok(Reply::PullRequests(self.pull_requests().await?)),
            Request::Fetch => self.fetch().await?,
            Request::Pull { rebase } => {
                self.branch().await?.ok_or(GitError::NoBranch)?;
                self.fetch().await?;
                let _turn = self.turn().await;
                self.take_in(rebase).await?;
            }
            Request::Push { force } => self.push(force).await?,
            Request::Propose { branch } => self.propose(&branch).await?,
            Request::Commit(commit) => {
                let pushes = commit.push;
                self.change(Request::Commit(commit)).await?;
                if pushes {
                    self.push(false).await?;
                }
            }
            change => self.change(change).await?,
        }

        Ok(Reply::State(self.state().await?))
    }

    async fn change(&self, request: Request) -> Result<(), GitError> {
        let _turn = self.turn().await;
        match request {
            Request::Stage { paths } => self.stage(&paths).await?,
            Request::StageAll => {
                self.run(&["add", "--all", "--", ":/"]).await?;
            }
            Request::Unstage { paths } => self.unstage(&paths).await?,
            Request::MoveHunk { path, side, hunk } => self.move_hunk(&path, side, &hunk).await?,
            Request::Discard { paths } => self.discard(&paths).await?,
            Request::Commit(commit) => self.commit(commit).await?,
            Request::UndoCommit => self.undo_commit().await?,
            Request::Switch { branch } => self.switch(&branch).await?,
            Request::CreateBranch { name } => self.create_branch(&name).await?,
            Request::SyncStack => self.sync_stack().await?,
            _ => {}
        }

        Ok(())
    }

    /// The branch that is checked out, for a list of chats.
    pub async fn branch(&self) -> Result<Option<String>, GitError> {
        self.ask(&["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
    }

    async fn state(&self) -> Result<State, GitError> {
        let is_repository = self.ask(&["rev-parse", "--is-inside-work-tree"]).await?;
        if is_repository.as_deref() != Some("true") {
            return Ok(State::NoRepository);
        }

        Ok(State::Repository(self.repository().await?))
    }
}

/// Matches exactly this file, from the top of the repository.
fn exactly(path: &str) -> String {
    format!(":(top,literal){path}")
}
