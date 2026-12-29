use workspaces_protocol::git::{Commit, Hunk, Side};

use super::{Git, GitError, exactly};

impl Git {
    pub(super) async fn stage(&self, paths: &[String]) -> Result<(), GitError> {
        self.run_on(&["add", "--all"], paths).await
    }

    pub(super) async fn unstage(&self, paths: &[String]) -> Result<(), GitError> {
        if self.has_commit().await? {
            return self.run_on(&["reset", "--quiet"], paths).await;
        }

        self.run_on(&["rm", "--cached", "-r", "--quiet"], paths)
            .await
    }

    /// Stages a hunk of the unstaged side, or takes one of the staged side back.
    pub(super) async fn move_hunk(
        &self,
        path: &str,
        side: Side,
        hunk: &Hunk,
    ) -> Result<(), GitError> {
        let (bytes, patch) = self.patch(path, side).await?;
        let patch = patch.ok_or(GitError::FileChanged)?;
        let place = patch.diff.hunks.iter().position(|other| other == hunk);
        let place = place.ok_or(GitError::FileChanged)?;
        let is_new_file =
            side == Side::Unstaged && self.new_files(&[exactly(path)]).await?.contains(path);
        if is_new_file {
            return self.stage(&[path.to_owned()]).await;
        }

        let mut input = bytes[patch.header].to_vec();
        input.extend_from_slice(&bytes[patch.hunks[place].clone()]);
        let mut arguments = vec!["apply", "--cached", "--whitespace=nowarn"];
        if side == Side::Staged {
            arguments.push("--reverse");
        }

        arguments.push("-");
        let output = self.try_run(&arguments, &input).await?;
        if output.code != 0 {
            return Err(output.refusal());
        }

        Ok(())
    }

    /// Deletes a file that Git does not know, and takes any other back to what is
    /// staged.
    pub(super) async fn discard(&self, paths: &[String]) -> Result<(), GitError> {
        let exact: Vec<String> = paths.iter().map(|path| exactly(path)).collect();
        if exact.is_empty() {
            return Ok(());
        }

        let new = self.new_files(&exact).await?;
        let (new, known): (Vec<String>, Vec<String>) =
            paths.iter().cloned().partition(|path| new.contains(path));
        self.run_on(&["clean", "--force", "--quiet"], &new).await?;
        self.run_on(&["restore", "--worktree"], &known).await
    }

    async fn run_on(&self, command: &[&str], paths: &[String]) -> Result<(), GitError> {
        if paths.is_empty() {
            return Ok(());
        }

        let command = command.iter().map(|part| (*part).to_owned());
        let mut arguments: Vec<String> = command.collect();
        arguments.push("--".to_owned());
        arguments.extend(paths.iter().map(|path| exactly(path)));
        self.run(&arguments).await?;
        Ok(())
    }

    pub(super) async fn commit(&self, commit: Commit) -> Result<(), GitError> {
        let has_message = !commit.message.trim().is_empty();
        let mut arguments = vec!["commit", "--quiet"];
        match (has_message, commit.amend) {
            (true, _) => arguments.push("--file=-"),
            (false, true) => arguments.push("--no-edit"),
            (false, false) => return Err(GitError::NoMessage),
        }

        let options = [
            (commit.amend, "--amend"),
            (commit.sign_off, "--signoff"),
            (commit.skip_hooks, "--no-verify"),
        ];
        arguments.extend(
            options
                .iter()
                .filter(|(is_on, _)| *is_on)
                .map(|(_, name)| name),
        );
        let output = self.try_run(&arguments, commit.message.as_bytes()).await?;
        if output.code != 0 {
            return Err(output.refusal());
        }

        Ok(())
    }

    pub(super) async fn undo_commit(&self) -> Result<(), GitError> {
        let has_parent = self.holds(&["rev-parse", "--verify", "--quiet", "HEAD^"]);
        if has_parent.await? {
            self.run(&["reset", "--soft", "HEAD^"]).await?;
        } else {
            self.run(&["update-ref", "-d", "HEAD"]).await?;
        }

        Ok(())
    }

    /// Makes a branch of the server on this machine if there is none.
    pub(super) async fn switch(&self, branch: &str) -> Result<(), GitError> {
        let here = format!("refs/heads/{branch}");
        let is_here = self
            .holds(&["show-ref", "--verify", "--quiet", &here])
            .await?;
        if is_here {
            self.run(&[
                "switch",
                "--quiet",
                "--no-guess",
                "--end-of-options",
                branch,
            ])
            .await?;
        } else {
            self.run(&["switch", "--quiet", "--track", "--end-of-options", branch])
                .await?;
        }

        Ok(())
    }

    pub(super) async fn create_branch(&self, name: &str) -> Result<(), GitError> {
        self.run(&["check-ref-format", "--branch", name])
            .await
            .map_err(|_| GitError::Refused(format!("{name} cannot be the name of a branch")))?;
        self.run(&["switch", "--quiet", "--create", name]).await?;
        Ok(())
    }

    async fn has_commit(&self) -> Result<bool, GitError> {
        self.holds(&["rev-parse", "--verify", "--quiet", "HEAD"])
            .await
    }
}
