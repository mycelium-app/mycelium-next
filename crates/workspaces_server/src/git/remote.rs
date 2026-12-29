use workspaces_protocol::git::OutOfReach;

use super::{
    Git, GitError,
    run::{LONGEST_WAIT, Output},
    stack::full,
};

impl Git {
    pub(super) async fn fetch(&self) -> Result<(), GitError> {
        self.reach(&["fetch", "--prune"]).await
    }

    /// Brings what was fetched into the current branch.
    pub(super) async fn take_in(&self, rebase: bool) -> Result<(), GitError> {
        let is_merging = self.holds(&["rev-parse", "--verify", "--quiet", "MERGE_HEAD"]);
        if is_merging.await? {
            return Err(GitError::Merging);
        }

        let upstream = self.holds(&["rev-parse", "--verify", "--quiet", "@{upstream}"]);
        if !upstream.await? {
            return Err(GitError::NoUpstream);
        }

        let (arguments, undo) = if rebase {
            (["rebase", "--quiet", "@{upstream}"], "rebase")
        } else {
            (["merge", "--no-edit", "@{upstream}"], "merge")
        };
        let output = self.try_run(&arguments, &[]).await?;
        if output.code == 0 {
            return Ok(());
        }

        let had_started = self.holds(&[undo, "--abort"]).await?;
        Err(if had_started {
            GitError::Conflict
        } else {
            output.refusal()
        })
    }

    pub(super) async fn push(&self, force: bool) -> Result<(), GitError> {
        let branch = self.branch().await?.ok_or(GitError::NoBranch)?;
        let mut arguments = vec!["push", "--quiet"];
        if force {
            arguments.push("--force-with-lease");
        }

        let server;
        if !self.has_upstream(&branch).await? {
            server = self.server().await?.ok_or(GitError::NoServer)?;
            arguments.extend(["--set-upstream", &server, &branch]);
        }

        self.reach(&arguments).await
    }

    /// Pushes a branch that need not be checked out. One that follows a branch on another
    /// server goes on following that.
    pub(super) async fn push_branch(&self, branch: &str) -> Result<(), GitError> {
        let server = self.server().await?.ok_or(GitError::NoServer)?;
        let refs = format!("refs/heads/{branch}:refs/heads/{branch}");
        let mut arguments = vec!["push", "--quiet"];
        let name = full(branch);
        let follows = ["for-each-ref", "--format=%(upstream)", &name];
        let follows = self.ask(&follows).await?;
        let here = format!("refs/remotes/{server}/");
        if follows.is_none_or(|follows| follows.starts_with(&here)) {
            arguments.push("--set-upstream");
        }

        arguments.extend([server.as_str(), &refs]);
        self.reach(&arguments).await
    }

    /// Whether the server has a branch of this name, as far as this repository knows.
    pub(super) async fn is_on_server(&self, branch: &str) -> Result<bool, GitError> {
        let Some(server) = self.server().await? else {
            return Ok(false);
        };
        let there = format!("refs/remotes/{server}/{branch}");
        self.holds(&["rev-parse", "--verify", "--quiet", &there])
            .await
    }

    /// Whether the server has every commit of the branch, under the same name.
    pub(super) async fn is_pushed(&self, branch: &str) -> Result<bool, GitError> {
        let Some(server) = self.server().await? else {
            return Ok(false);
        };
        let there = format!("refs/remotes/{server}/{branch}");
        self.holds(&["merge-base", "--is-ancestor", &full(branch), &there])
            .await
    }

    pub(super) async fn has_upstream(&self, branch: &str) -> Result<bool, GitError> {
        let upstream = format!("{branch}@{{upstream}}");
        self.holds(&["rev-parse", "--verify", "--quiet", &upstream])
            .await
    }

    /// What this repository calls the server that new branches go to.
    pub(super) async fn server(&self) -> Result<Option<String>, GitError> {
        let servers = self.ask(&["remote"]).await?.unwrap_or_default();
        let origin = servers.lines().find(|name| *name == "origin");
        let server = origin.or_else(|| servers.lines().next());
        Ok(server.map(str::to_owned))
    }

    /// Runs what needs a server. A person may be asked about it first, so it can
    /// take long.
    async fn reach(&self, arguments: &[&str]) -> Result<(), GitError> {
        let output = self.run_for(LONGEST_WAIT, arguments, &[]).await?;
        if output.code == 0 {
            return Ok(());
        }

        Err(match out_of_reach(&output) {
            Some((server, why)) => GitError::OutOfReach { server, why },
            None => output.refusal(),
        })
    }
}

/// Reads what Git, curl and ssh say in English when the policy of a chat is why
/// they cannot go on.
fn out_of_reach(output: &Output) -> Option<(String, OutOfReach)> {
    output.error.lines().find_map(|line| {
        let is_refused = line.contains("CONNECT tunnel failed, response 403")
            || line.contains("HTTP code 403 from proxy after CONNECT");
        if is_refused {
            return Some((server_of_address(line)?, OutOfReach::Refused));
        }

        let lacks_login = line.contains("could not read Username for")
            || line.contains("could not read Password for")
            || line.contains("Authentication failed for");
        if lacks_login {
            return Some((server_of_address(line)?, OutOfReach::NoLogin));
        }

        let (login, _) = line.split_once(": Permission denied (")?;
        let (_, server) = login.rsplit_once('@')?;
        Some((server.to_owned(), OutOfReach::NoLogin))
    })
}

/// The server in the first address of a line, without a user name or a port.
pub(super) fn server_of_address(line: &str) -> Option<String> {
    let (_, address) = line.split_once("://")?;
    let end = address.find(['/', '\'', '"']).unwrap_or(address.len());
    let server = &address[..end];
    let server = server.rsplit_once('@').map_or(server, |(_, server)| server);
    let server = server.split_once(':').map_or(server, |(server, _)| server);
    (!server.is_empty()).then(|| server.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(error: &str) -> Option<(String, OutOfReach)> {
        out_of_reach(&Output {
            code: 128,
            bytes: Vec::new(),
            error: error.to_owned(),
            is_cut: false,
        })
    }

    #[test]
    fn a_server_is_named_without_the_login_in_its_address() {
        let said = "fatal: unable to access 'https://sam:pass@git.example.com:8443/harbour/': \
                    Received HTTP code 403 from proxy after CONNECT";
        let expected = ("git.example.com".to_owned(), OutOfReach::Refused);
        assert_eq!(read(said), Some(expected));
    }

    #[test]
    fn a_missing_key_is_a_missing_login() {
        let said = "git@git.example.com: Permission denied (publickey).\r\n\
                    fatal: Could not read from remote repository.";
        let expected = ("git.example.com".to_owned(), OutOfReach::NoLogin);
        assert_eq!(read(said), Some(expected));
    }

    #[test]
    fn what_the_server_itself_refuses_is_not_about_the_chat() {
        let said = "fatal: unable to access 'https://git.example.com/harbour/': \
                    The requested URL returned error: 403";
        assert_eq!(read(said), None);
    }
}
