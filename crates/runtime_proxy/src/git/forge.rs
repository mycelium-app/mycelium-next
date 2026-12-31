//! What GitLab and GitHub say about a token, and the repositories it reaches.

use std::collections::BTreeSet;

use hyper::{
    HeaderMap, StatusCode,
    header::{ACCEPT, AUTHORIZATION, HeaderValue, LINK, USER_AGENT},
};
use jiff::{civil, fmt::strtime, tz::TimeZone};
use reqwest::{Client, Url};
use runtime_protocol::{
    git::{CheckedToken, Forge, FoundRepository, Repository, RepositorySearch},
    id::Timestamp,
};
use runtime_proxy::messages::git::Login;
use serde::{Deserialize, de::DeserializeOwned};

use super::{
    authority,
    request::{pasted, small},
};

const LONGEST_REPLY: usize = 8 * 1024 * 1024;

/// GitHub cannot search in the repositories of one person and their organisations, so its
/// list is read until enough match.
const PAGES_AT_ONCE: u32 = 10;
const PAGE: usize = 50;

/// Never says what was sent, because that includes the token.
#[derive(Debug, thiserror::Error)]
pub enum ForgeError {
    #[error("{0}")]
    Address(#[from] authority::AuthorityError),
    #[error("The server refuses the token")]
    LoginRefused,
    #[error("The token has characters that cannot be sent")]
    Token,
    #[error("The server does not answer. Check its address, and that its certificate is valid")]
    Unreachable,
    #[error("The server answered with status {0}. Check its address, and try again later")]
    Status(u16),
    #[error("The token lacks the permission {0}, so there is no list of repositories")]
    Permission(&'static str),
    #[error("This address does not answer like {0}. Check it")]
    NotAForge(&'static str),
    #[error("This page of the list does not exist")]
    Page,
}

struct Interface<'a> {
    client: &'a Client,
    forge: Forge,
    /// Of the server itself, without a slash at the end.
    address: String,
    base: String,
    headers: HeaderMap,
}

#[derive(Deserialize)]
struct GitLabUser {
    username: String,
}

#[derive(Deserialize)]
struct GitLabToken {
    expires_at: Option<String>,
    scopes: Vec<String>,
}

#[derive(Deserialize)]
struct GitLabProject {
    path_with_namespace: String,
    ssh_url_to_repo: Option<String>,
}

#[derive(Deserialize)]
struct GitHubUser {
    login: String,
}

#[derive(Deserialize)]
struct GitHubRepository {
    full_name: String,
    ssh_url: Option<String>,
}

/// Its name with its owner, and its SSH address.
type Listed = (String, Option<String>);

pub async fn check(client: &Client, login: &Login) -> Result<CheckedToken, ForgeError> {
    let interface = Interface::new(client, login)?;

    match login.forge {
        Forge::GitLab => interface.check_gitlab().await,
        Forge::GitHub => interface.check_github().await,
    }
}

/// The repositories, and what to ask with for more.
pub async fn list(
    client: &Client,
    login: &Login,
    search: &RepositorySearch,
) -> Result<(Vec<FoundRepository>, Option<String>), ForgeError> {
    let interface = Interface::new(client, login)?;
    let page: u32 = match &search.after {
        Some(after) => after.parse().map_err(|_| ForgeError::Page)?,
        None => 1,
    };
    let wanted = search.search.trim();
    let (listed, next) = match login.forge {
        Forge::GitLab => interface.gitlab_projects(wanted, page, PAGE).await?,
        Forge::GitHub => interface.search_github(wanted, page).await?,
    };
    let found = listed.into_iter().map(|(name, _)| FoundRepository {
        repository: Repository {
            tool: search.tool,
            address: format!("{}/{name}", interface.address),
        },
        name,
    });

    Ok((found.collect(), next.map(|page| page.to_string())))
}

impl<'a> Interface<'a> {
    fn new(client: &'a Client, login: &Login) -> Result<Self, ForgeError> {
        let url = authority::https(&login.address)?;
        let address = url.as_str().trim_end_matches('/').to_owned();
        let base = match login.forge {
            Forge::GitLab => format!("{address}/api/v4"),
            Forge::GitHub if url.host_str() == Some("github.com") => {
                "https://api.github.com".to_owned()
            }
            Forge::GitHub => format!("{address}/api/v3"),
        };
        let token = pasted(&login.token);
        let mut value =
            HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| ForgeError::Token)?;
        value.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, value);
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(USER_AGENT, HeaderValue::from_static("mycelium-runtime"));

        Ok(Self {
            client,
            forge: login.forge,
            address,
            base,
            headers,
        })
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<(T, HeaderMap), ForgeError> {
        let mut address =
            Url::parse(&format!("{}{path}", self.base)).map_err(|_| ForgeError::Unreachable)?;
        if !query.is_empty() {
            address.query_pairs_mut().extend_pairs(query);
        }

        let request = self.client.get(address).headers(self.headers.clone());
        let reply = request.send().await.map_err(|_| ForgeError::Unreachable)?;
        match reply.status() {
            StatusCode::UNAUTHORIZED => return Err(ForgeError::LoginRefused),
            status if !status.is_success() => return Err(ForgeError::Status(status.as_u16())),
            _ => {}
        }

        let headers = reply.headers().clone();
        let body = small(reply, LONGEST_REPLY).await;
        let body = body.ok_or(ForgeError::Unreachable)?;
        let name = match self.forge {
            Forge::GitLab => "GitLab",
            Forge::GitHub => "GitHub",
        };
        let body = serde_json::from_slice(&body).map_err(|_| ForgeError::NotAForge(name))?;

        Ok((body, headers))
    }

    async fn check_gitlab(&self) -> Result<CheckedToken, ForgeError> {
        let about = self
            .get::<GitLabToken>("/personal_access_tokens/self", &[])
            .await;
        let about = match about {
            Ok((about, _)) => Some(about),
            Err(ForgeError::Status(400..=499)) => None,
            Err(error) => return Err(error),
        };
        let account = match self.get::<GitLabUser>("/user", &[]).await {
            Ok((user, _)) => Some(user.username),
            Err(ForgeError::Status(403)) => None,
            Err(error) => return Err(error),
        };
        let lists = about.as_ref().map_or(account.is_some(), |about| {
            let mut scopes = about.scopes.iter();
            scopes.any(|scope| scope == "api" || scope == "read_api")
        });
        let listed = if lists {
            self.gitlab_projects("", 1, 1).await?.0
        } else {
            Vec::new()
        };
        let expires_at = about
            .and_then(|about| about.expires_at)
            .and_then(|day| day.parse::<civil::Date>().ok())
            .and_then(|day| day.to_zoned_datetime(TimeZone::UTC).ok())
            .and_then(|at| timestamp(at.timestamp()));

        Ok(CheckedToken {
            account,
            expires_at,
            ssh_addresses: self.ssh_addresses(listed.first()),
            missing_permission: (!lists).then(|| "read_api".to_owned()),
        })
    }

    async fn gitlab_projects(
        &self,
        search: &str,
        page: u32,
        most: usize,
    ) -> Result<(Vec<Listed>, Option<u32>), ForgeError> {
        let (page, most) = (page.to_string(), most.to_string());
        let mut query = vec![
            ("membership", "true"),
            ("simple", "true"),
            ("order_by", "last_activity_at"),
            ("sort", "desc"),
            ("per_page", &most),
            ("page", &page),
        ];
        if !search.is_empty() {
            query.extend([("search", search), ("search_namespaces", "true")]);
        }

        let found = self.get::<Vec<GitLabProject>>("/projects", &query).await;
        let (found, headers) = found.map_err(|error| match error {
            ForgeError::Status(403) => ForgeError::Permission("read_api"),
            error => error,
        })?;
        let next = headers
            .get("x-next-page")
            .and_then(|next| next.to_str().ok()?.parse().ok());
        let found = found
            .into_iter()
            .map(|project| (project.path_with_namespace, project.ssh_url_to_repo));

        Ok((found.collect(), next))
    }

    async fn check_github(&self) -> Result<CheckedToken, ForgeError> {
        let (user, headers) = self.get::<GitHubUser>("/user", &[]).await?;
        let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
        let expires_at = text("github-authentication-token-expiration").and_then(expiry);
        // Only a classic token has scopes.
        let lists = text("x-oauth-scopes").is_none_or(|scopes| {
            let mut scopes = scopes.split(',').map(str::trim);
            scopes.any(|scope| scope == "repo")
        });
        let first = match self.github_repositories(1, 1).await {
            Ok((listed, _)) => listed.into_iter().next(),
            Err(ForgeError::Permission(_)) => None,
            Err(error) => return Err(error),
        };

        Ok(CheckedToken {
            account: Some(user.login),
            expires_at,
            ssh_addresses: self.ssh_addresses(first.as_ref()),
            missing_permission: (!lists).then(|| "repo".to_owned()),
        })
    }

    async fn github_repositories(
        &self,
        page: u32,
        most: usize,
    ) -> Result<(Vec<Listed>, Option<u32>), ForgeError> {
        let (number, most) = (page.to_string(), most.to_string());
        let query = [("sort", "pushed"), ("per_page", &most), ("page", &number)];
        let found = self
            .get::<Vec<GitHubRepository>>("/user/repos", &query)
            .await;
        let (found, headers) = found.map_err(|error| match error {
            ForgeError::Status(403) => ForgeError::Permission("repo"),
            error => error,
        })?;
        let links = headers.get(LINK).and_then(|links| links.to_str().ok());
        let has_next = links.is_some_and(|links| links.contains("rel=\"next\""));
        let found = found
            .into_iter()
            .map(|repository| (repository.full_name, repository.ssh_url));

        Ok((found.collect(), has_next.then(|| page.saturating_add(1))))
    }

    async fn search_github(
        &self,
        search: &str,
        first: u32,
    ) -> Result<(Vec<Listed>, Option<u32>), ForgeError> {
        let search = search.to_lowercase();
        let mut found = Vec::new();
        let mut next = Some(first);
        for _ in 0..PAGES_AT_ONCE {
            let Some(page) = next else {
                break;
            };
            let (listed, after) = self.github_repositories(page, PAGE).await?;
            found.extend(
                listed
                    .into_iter()
                    .filter(|(name, _)| name.to_lowercase().contains(&search)),
            );
            next = after;
            if found.len() >= PAGE {
                break;
            }
        }

        Ok((found, next))
    }

    /// As the server writes them, or as they usually are if it has no repository to show.
    fn ssh_addresses(&self, listed: Option<&Listed>) -> BTreeSet<String> {
        let shown = listed.and_then(|(name, address)| {
            let end = format!("{name}.git");

            address.as_deref()?.strip_suffix(&end)
        });
        let host = Url::parse(&self.address)
            .ok()
            .and_then(|address| address.host_str().map(str::to_owned))
            .unwrap_or_default();
        let shown = match shown {
            Some(shown) => shown.to_owned(),
            None => format!("git@{host}:"),
        };
        let mut addresses = BTreeSet::from([shown.clone()]);
        // Both forms of an address on the usual port mean the same.
        if let Some(short) = shown.strip_suffix(':') {
            addresses.insert(format!("ssh://{short}/"));
        } else if let Some(long) = shown.strip_prefix("ssh://")
            && let Some(login) = long.strip_suffix('/')
            && !login.contains(['/', ':'])
        {
            addresses.insert(format!("{login}:"));
        }

        if self.base == "https://api.github.com" {
            addresses.insert("ssh://git@ssh.github.com:443/".to_owned());
        }

        addresses
    }
}

/// GitHub writes `2027-01-31 09:00:00 UTC`, or an offset such as `+0000`.
fn expiry(text: &str) -> Option<Timestamp> {
    let text = text.replace("UTC", "+0000");
    let at = strtime::parse("%Y-%m-%d %H:%M:%S %z", text).ok()?;

    timestamp(at.to_timestamp().ok()?)
}

fn timestamp(at: jiff::Timestamp) -> Option<Timestamp> {
    at.as_millisecond().try_into().ok().map(Timestamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expiry_of_github_is_read_in_both_forms() {
        let at = Some(Timestamp(1_801_386_000_000));
        assert_eq!(expiry("2027-01-31 09:00:00 UTC"), at);
        assert_eq!(expiry("2027-01-31 10:00:00 +0100"), at);
        assert_eq!(expiry("soon"), None);
    }
}
