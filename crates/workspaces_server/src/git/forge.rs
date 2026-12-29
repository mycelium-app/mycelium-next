//! Pull requests, through the command line programs of GitHub and GitLab. They run
//! under the policy of the chat, with the login that it gives them.

use std::net::IpAddr;

use serde::{Deserialize, de::DeserializeOwned};
use workspaces_protocol::git::{OutOfReach, PullRequest, PullRequestState};

use super::{
    Git, GitError,
    remote::server_of_address,
    run::{LONGEST_WAIT, Output},
    stack::full,
};

/// What `env` ends with if there is no such program.
const NO_PROGRAM: i32 = 127;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Forge {
    GitHub,
    GitLab,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OfGitHub {
    number: u64,
    state: String,
    is_draft: bool,
    /// Another copy of the repository has a branch of the same name.
    is_cross_repository: bool,
}

#[derive(Deserialize)]
struct OfGitLab {
    iid: u64,
    state: String,
    #[serde(default)]
    draft: bool,
    source_project_id: Option<u64>,
    target_project_id: Option<u64>,
}

/// Where the repository of a chat is.
#[derive(Debug, PartialEq, Eq)]
struct Server {
    /// Such as `git.example.com`.
    name: String,
    /// The name, with the port that its website has.
    address: String,
    /// Such as `example/harbour`.
    path: String,
}

impl Server {
    /// For the programs, which would choose any repository that the folder knows. It has
    /// no user name and no password.
    fn repository(&self) -> String {
        format!("https://{}/{}", self.address, self.path)
    }
}

impl Forge {
    fn program(self) -> &'static str {
        match self {
            Self::GitHub => "gh",
            Self::GitLab => "glab",
        }
    }

    /// The server whose login it uses without being told to.
    fn home(self) -> &'static str {
        match self {
            Self::GitHub => "github.com",
            Self::GitLab => "gitlab.com",
        }
    }

    /// Those that a server can be, by its name.
    fn of(server: &str) -> &'static [Self] {
        if server.contains("github") {
            &[Self::GitHub]
        } else if server.contains("gitlab") {
            &[Self::GitLab]
        } else {
            &[Self::GitLab, Self::GitHub]
        }
    }
}

impl Git {
    pub(super) async fn pull_requests(&self) -> Result<Option<Vec<PullRequest>>, GitError> {
        let Some(server) = self.forge_server().await? else {
            return Ok(None);
        };
        let current = self.branch().await?;
        let shape = self.shape(current.as_deref()).await?;
        let Some(first) = shape.as_ref().and_then(|shape| shape.branches.first()) else {
            return Ok(Some(Vec::new()));
        };

        let Some((forge, newest)) = self.find_forge(&server, first).await? else {
            return Ok(None);
        };
        let mut found: Vec<PullRequest> = newest.into_iter().collect();
        for branch in shape.iter().flat_map(|shape| &shape.branches).skip(1) {
            found.extend(self.newest(forge, &server, branch).await?);
        }

        Ok(Some(found))
    }

    pub(super) async fn propose(&self, branch: &str) -> Result<(), GitError> {
        let _turn = self.turn_to_propose().await;
        let server = self.forge_server().await?.ok_or(GitError::NoServer)?;
        let not_in_stack = || GitError::NotInStack(branch.to_owned());
        let shape = self.shape(Some(branch)).await?.ok_or_else(not_in_stack)?;
        let parent = shape.parents.get(branch).ok_or_else(not_in_stack)?;
        let own = format!("{}..{}", full(parent), full(branch));
        let log = ["log", "--reverse", "--format=%s%x00%b%x00", &own, "--"];
        let commits = self.run(&log).await?.fields();
        let [title, text, ..] = commits.as_slice() else {
            return Err(GitError::NothingToPropose(branch.to_owned()));
        };
        if *parent != shape.main && !self.is_on_server(parent).await? {
            return Err(GitError::ParentNotPushed(parent.clone()));
        }

        let forge = self.find_forge(&server, branch).await?;
        let (forge, newest) = forge.ok_or(GitError::NoForge)?;
        let is_open = newest.is_some_and(|newest| {
            matches!(
                newest.state,
                PullRequestState::Open | PullRequestState::Draft
            )
        });
        if is_open {
            return Ok(());
        }

        if !self.is_pushed(branch).await? {
            self.push_branch(branch).await?;
        }

        let title = format!("--title={title}");
        let text = text.trim();
        let head_repository = format!("--head={}", server.repository());
        let (create, [head, base, body], text): (&[&str], _, _) = match forge {
            Forge::GitHub => (
                &["pr", "create"],
                ["--head", "--base", "--body"],
                text.to_owned(),
            ),
            Forge::GitLab => (
                &["mr", "create", "--yes", head_repository.as_str()],
                ["--source-branch", "--target-branch", "--description"],
                for_gitlab(text),
            ),
        };
        let head = format!("{head}={branch}");
        let base = format!("{base}={parent}");
        let body = format!("{body}={text}");
        let options = [head.as_str(), &base, &title, &body];
        let create = [create, &options].concat();
        self.ask_forge(forge, &server, &create).await?;
        Ok(())
    }

    /// `None` if the repository has no server, or its server is a folder.
    async fn forge_server(&self) -> Result<Option<Server>, GitError> {
        let Some(server) = self.server().await? else {
            return Ok(None);
        };
        let address = self.ask(&["remote", "get-url", &server]).await?;
        let Some(address) = address else {
            return Ok(None);
        };
        let Some(server) = server_of(&address) else {
            return Ok(None);
        };
        if is_website(&address) {
            return Ok(Some(server));
        }

        let name = self.website_of(&server.name).await?;
        Ok(Some(Server {
            address: name.clone(),
            name,
            ..server
        }))
    }

    /// The name that the website of an SSH server has, which can be an alias in the
    /// settings of `ssh`. This connects to nothing.
    async fn website_of(&self, server: &str) -> Result<String, GitError> {
        let settings = ["ssh", "-G", "--", server];
        let settings = self.run_program(LONGEST_WAIT, &settings, &[]).await?;
        let text = settings.text();
        let mut lines = text.lines();
        let meant = lines.find_map(|line| line.strip_prefix("hostname "));
        let meant = meant.filter(|meant| settings.code == 0 && meant.parse::<IpAddr>().is_err());
        let name = meant.unwrap_or(server).to_lowercase();
        Ok(match name.as_str() {
            "ssh.github.com" => Forge::GitHub.home().to_owned(),
            "altssh.gitlab.com" => Forge::GitLab.home().to_owned(),
            _ => name,
        })
    }

    /// The program that knows the server, with what it says of the branch. `None` if
    /// the name of the server does not tell what it is, and no program knows it.
    async fn find_forge(
        &self,
        server: &Server,
        branch: &str,
    ) -> Result<Option<(Forge, Option<PullRequest>)>, GitError> {
        let forges = Forge::of(&server.name);
        let mut first_problem = None;
        for forge in forges {
            match self.check_login(*forge, server).await {
                Ok(()) => return Ok(Some((*forge, self.newest(*forge, server, branch).await?))),
                Err(error) if forges.len() == 1 => return Err(error),
                Err(GitError::NoProgram(_)) => {}
                Err(GitError::OutOfReach {
                    why: OutOfReach::NoLogin,
                    ..
                }) => {}
                Err(error) => {
                    first_problem.get_or_insert(error);
                }
            }
        }

        first_problem.map_or(Ok(None), Err)
    }

    /// Fails unless the person signed the program in to this server. Told which repository
    /// to use, `gh`, and `glab` before October 2026, would send a token from the
    /// environment to any server.
    async fn check_login(&self, forge: Forge, server: &Server) -> Result<(), GitError> {
        if server.address == forge.home() {
            return Ok(());
        }

        let name = match forge {
            Forge::GitHub => &server.name,
            Forge::GitLab => &server.address,
        };
        if forge == Forge::GitLab && self.gitlab_of_environment().await?.as_ref() == Some(name) {
            return Ok(());
        }

        let hostname = format!("--hostname={name}");
        let status = ["auth", "status", hostname.as_str()];
        let status = self.run_forge(forge, &status).await?;
        let said = status.text();
        let mut lines = said.lines().chain(status.error.lines());
        if lines.any(|line| line.trim() == name) {
            return Ok(());
        }

        Err(problem_of(forge, &server.name, &status))
    }

    /// The server that a token in the environment is for. `glab config get host` would do,
    /// but before late 2026 it believes a file in the repository.
    async fn gitlab_of_environment(&self) -> Result<Option<String>, GitError> {
        let print = r#"printf '%s\n' "${GITLAB_HOST:-${GITLAB_URI:-$GL_HOST}}""#;
        let command = ["sh", "-c", print];
        let printed = self.run_program(LONGEST_WAIT, &command, &[]).await?;
        let said = printed.text();
        let address = said
            .split_once("://")
            .map_or(&*said, |(_, address)| address);
        let host = address.split('/').next().unwrap_or_default();
        Ok((!host.is_empty()).then(|| host.to_lowercase()))
    }

    /// The open pull request of the branch, or else its newest one.
    async fn newest(
        &self,
        forge: Forge,
        server: &Server,
        branch: &str,
    ) -> Result<Option<PullRequest>, GitError> {
        let head = match forge {
            Forge::GitHub => format!("--head={branch}"),
            Forge::GitLab => format!("--source-branch={branch}"),
        };
        let list: &[&str] = match forge {
            Forge::GitHub => &[
                "pr",
                "list",
                "--state=all",
                "--limit=100",
                "--json=number,state,isDraft,isCrossRepository",
                &head,
            ],
            Forge::GitLab => &[
                "mr",
                "list",
                "--all",
                "--per-page=100",
                "--output=json",
                &head,
            ],
        };
        let output = self.ask_forge(forge, server, list).await?;
        let newest = match forge {
            Forge::GitHub => {
                let found: Vec<OfGitHub> = read(forge, &output)?;
                let own = found.into_iter().filter(|found| !found.is_cross_repository);
                own.max_by_key(|found| (found.state == "OPEN", found.number))
                    .map(|found| (found.number, found.state, found.is_draft))
            }
            Forge::GitLab => {
                let found: Vec<OfGitLab> = read(forge, &output)?;
                let own = found
                    .into_iter()
                    .filter(|found| found.source_project_id == found.target_project_id);
                own.max_by_key(|found| (found.state == "opened", found.iid))
                    .map(|found| (found.iid, found.state, found.draft))
            }
        };
        Ok(newest.map(|(number, state, is_draft)| PullRequest {
            branch: branch.to_owned(),
            number,
            state: match state.to_lowercase().as_str() {
                "merged" => PullRequestState::Merged,
                "closed" => PullRequestState::Closed,
                _ if is_draft => PullRequestState::Draft,
                _ => PullRequestState::Open,
            },
        }))
    }

    async fn ask_forge(
        &self,
        forge: Forge,
        server: &Server,
        arguments: &[&str],
    ) -> Result<Output, GitError> {
        let repository = format!("--repo={}", server.repository());
        let arguments = [arguments, &[repository.as_str()]].concat();
        let output = self.run_forge(forge, &arguments).await?;
        if output.code == 0 {
            return Ok(output);
        }

        Err(problem_of(forge, &server.name, &output))
    }

    async fn run_forge(&self, forge: Forge, arguments: &[&str]) -> Result<Output, GitError> {
        let mut command = vec![
            "NO_COLOR=1",
            "GLAB_NO_PROMPT=1",
            "GH_PROMPT_DISABLED=1",
            "GH_NO_UPDATE_NOTIFIER=1",
            "GLAB_CHECK_UPDATE=false",
            "GIT_TERMINAL_PROMPT=0",
            forge.program(),
        ];
        command.extend(arguments);
        self.run_program(LONGEST_WAIT, &command, &[]).await
    }
}

/// Why a program that did not end well could not go on.
fn problem_of(forge: Forge, server: &str, output: &Output) -> GitError {
    if output.code == NO_PROGRAM {
        return GitError::NoProgram(forge.program());
    }

    match out_of_reach(&output.error, server) {
        Some((server, why)) => GitError::OutOfReach { server, why },
        None => output.refusal(),
    }
}

/// GitLab carries out lines such as `/merge` as the person, and `glab` opens an editor
/// for a lone `-`.
fn for_gitlab(text: &str) -> String {
    if text == "-" {
        return String::new();
    }

    let lines = text.split('\n').map(|line| {
        let start = line.len() - line.trim_start().len();
        let (space, rest) = line.split_at(start);
        let escape = if rest.starts_with('/') { "\\" } else { "" };
        format!("{space}{escape}{rest}")
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn read<T: DeserializeOwned>(forge: Forge, output: &Output) -> Result<Vec<T>, GitError> {
    let read = serde_json::from_slice::<Option<Vec<T>>>(&output.bytes);
    let read = read.map_err(|_| GitError::OddAnswer(forge.program()))?;
    Ok(read.unwrap_or_default())
}

/// Reads what the programs say when the policy of a chat is why they cannot go on.
/// Both are written in Go, which ends the line with what a proxy answered.
fn out_of_reach(error: &str, server: &str) -> Option<(String, OutOfReach)> {
    error.lines().find_map(|line| {
        let line = line.trim_end();
        if line.ends_with("\": Forbidden") {
            let refused = server_of_address(line)?;
            return Some((refused, OutOfReach::Refused));
        }

        let lacks_login = line.contains("auth login")
            || line.contains("not logged into any")
            || line.contains("has not been authenticated")
            || line.contains("HTTP 401")
            || line.contains("401 Unauthorized")
            || line.contains(": 401 {");
        lacks_login.then(|| (server.to_owned(), OutOfReach::NoLogin))
    })
}

fn is_website(address: &str) -> bool {
    address.starts_with("https://") || address.starts_with("http://")
}

/// Of `https://git.example.com/example/harbour.git` or
/// `git@git.example.com:example/harbour.git`. `None` if it is no repository on a server
/// with pull requests.
fn server_of(address: &str) -> Option<Server> {
    let (place, path) = match address.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?,
        None => address.split_once(':')?,
    };
    let place = place.rsplit_once('@').map_or(place, |(_, place)| place);
    let place = place.to_lowercase();
    let name = place.split_once(':').map_or(&*place, |(name, _)| name);
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let is_repository = path.split('/').count() > 1;
    let is_server = !name.is_empty() && !name.contains('/');
    let address_there = if is_website(address) { &*place } else { name };
    (is_server && is_repository).then(|| Server {
        name: name.to_owned(),
        address: address_there.to_owned(),
        path: path.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_way_to_write_an_address_names_the_repository() {
        let cases = [
            (
                "https://sam:pass@git.example.com:8443/example/harbour.git",
                Some("https://git.example.com:8443/example/harbour"),
            ),
            (
                "ssh://git@git.example.com:2222/example/tools/harbour.git",
                Some("https://git.example.com/example/tools/harbour"),
            ),
            (
                "git@Git.example.com:example/harbour.git",
                Some("https://git.example.com/example/harbour"),
            ),
            ("https://git.example.com/harbour.git", None),
            ("file:///srv/example/harbour.git", None),
            ("/srv/harbour.git", None),
            ("../harbour:old/new.git", None),
        ];
        for (address, expected) in cases {
            let server = server_of(address);
            assert!(server.iter().all(|server| server.name == "git.example.com"));
            let repository = server.map(|server| server.repository());
            assert_eq!(repository.as_deref(), expected, "{address}");
        }
    }

    #[test]
    fn a_commit_cannot_give_gitlab_orders() {
        let text = "Try again\n/merge\n  /assign @sam\nSee a/b";
        let expected = "Try again\n\\/merge\n  \\/assign @sam\nSee a/b";
        assert_eq!(for_gitlab(text), expected);
        assert_eq!(for_gitlab("-"), "");
    }

    #[test]
    fn only_the_proxy_and_a_missing_login_are_about_the_chat() {
        let of = |said: &str| out_of_reach(said, "github.com");
        let refused = "Post \"https://api.github.com/graphql\": Forbidden";
        let expected = ("api.github.com".to_owned(), OutOfReach::Refused);
        assert_eq!(of(refused), Some(expected));

        let signed_out = "To get started with GitHub CLI, please run:  gh auth login";
        let expected = ("github.com".to_owned(), OutOfReach::NoLogin);
        assert_eq!(of(signed_out), Some(expected));

        assert_eq!(
            of("HTTP 403: Resource not accessible by personal access token"),
            None
        );
    }
}
