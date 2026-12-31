use runtime_protocol::{
    git::{CheckedToken, Forge, RepositorySearch},
    id::{GitToolId, Timestamp},
    mcp::Secret,
};
use runtime_proxy::messages::{
    Command, Reply,
    git::{ListRepositories, Login},
};
use serde_json::json;

use crate::support::{Internet, Machine, TOKEN};

fn login(forge: Forge) -> Login {
    let address = match forge {
        Forge::GitLab => "https://git.example.com",
        Forge::GitHub => "https://github.com/",
    };

    Login {
        forge,
        address: address.to_owned(),
        token: Secret::new(TOKEN),
    }
}

async fn list(machine: &Machine, forge: Forge, search: &str, after: Option<&str>) -> Reply {
    let command = ListRepositories {
        login: login(forge),
        search: RepositorySearch {
            group: None,
            tool: GitToolId::generate(),
            search: search.to_owned(),
            after: after.map(str::to_owned),
        },
    };

    machine.command(Command::ListRepositories(command)).await
}

fn names(reply: Reply) -> (Vec<(String, String)>, Option<String>) {
    let Reply::Repositories { found, next } = reply else {
        panic!("{reply:?}");
    };
    let found = found
        .into_iter()
        .map(|found| (found.name, found.repository.address));

    (found.collect(), next)
}

const PROJECTS: &str = "git.example.com/api/v4/projects?membership=true&simple=true&order_by=last_activity_at&sort=desc";
const REPOSITORIES: &str = "api.github.com/user/repos?sort=pushed";

#[tokio::test]
async fn gitlab_says_whose_a_token_is_and_what_it_can_do() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    let about = "git.example.com/api/v4/personal_access_tokens/self";
    let scopes = json!({ "scopes": ["write_repository", "read_api"], "expires_at": "2027-01-31" });
    internet.say(about, 200, &[], &scopes.to_string());
    let user = json!({ "username": "sam", "id": 1 });
    internet.say("git.example.com/api/v4/user", 200, &[], &user.to_string());
    let projects = json!([{
        "path_with_namespace": "studio/harbour",
        "ssh_url_to_repo": "ssh://git@ssh.example.com:2222/studio/harbour.git",
    }]);
    let first = format!("{PROJECTS}&per_page=1&page=1");
    internet.say(&first, 200, &[], &projects.to_string());

    assert_eq!(
        orion
            .command(Command::CheckToken(login(Forge::GitLab)))
            .await,
        Reply::TokenChecked(CheckedToken {
            account: Some("sam".to_owned()),
            expires_at: Some(Timestamp(1_801_353_600_000)),
            ssh_addresses: ["ssh://git@ssh.example.com:2222/".to_owned()].into(),
            missing_permission: None,
        })
    );
    let calls = internet.calls.lock().unwrap();
    let bearer = format!("Bearer {TOKEN}");
    assert!(
        calls
            .iter()
            .all(|call| call.login.as_ref() == Some(&bearer))
    );
}

#[tokio::test]
async fn github_says_whose_a_token_is_and_what_it_can_do() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    let headers = [
        ("x-oauth-scopes", "gist, public_repo"),
        (
            "github-authentication-token-expiration",
            "2027-01-31 09:00:00 UTC",
        ),
    ];
    let user = json!({ "login": "sam" });
    internet.say("api.github.com/user", 200, &headers, &user.to_string());
    let first = format!("{REPOSITORIES}&per_page=1&page=1");
    internet.say(&first, 200, &[], "[]");

    let addresses = [
        "git@github.com:",
        "ssh://git@github.com/",
        "ssh://git@ssh.github.com:443/",
    ];
    assert_eq!(
        orion
            .command(Command::CheckToken(login(Forge::GitHub)))
            .await,
        Reply::TokenChecked(CheckedToken {
            account: Some("sam".to_owned()),
            expires_at: Some(Timestamp(1_801_386_000_000)),
            ssh_addresses: addresses.map(str::to_owned).into(),
            missing_permission: Some("repo".to_owned()),
        })
    );
}

#[tokio::test]
async fn a_token_that_is_refused_is_told_apart_from_a_server_that_fails() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    let user = "git.example.com/api/v4/user";
    let echo = json!({ "message": format!("{TOKEN} is revoked") }).to_string();
    internet.say(user, 401, &[], &echo);
    internet.say(
        "git.example.com/api/v4/personal_access_tokens/self",
        401,
        &[],
        &echo,
    );
    internet.say("api.github.com/user", 500, &[], &echo);
    let refused = orion
        .command(Command::CheckToken(login(Forge::GitLab)))
        .await;
    assert_eq!(refused, Reply::LoginRefused);
    let failed = orion
        .command(Command::CheckToken(login(Forge::GitHub)))
        .await;
    let Reply::Failed { reason } = failed else {
        panic!("{failed:?}");
    };
    assert!(
        reason.contains("500") && !reason.contains(TOKEN),
        "{reason}"
    );
}

#[tokio::test]
async fn gitlab_lists_and_searches_its_repositories_in_pages() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    let project = |name: &str| json!([{ "path_with_namespace": name }]).to_string();
    let first = format!("{PROJECTS}&per_page=50&page=1");
    internet.say(
        &first,
        200,
        &[("x-next-page", "2")],
        &project("studio/harbour"),
    );
    let second = format!("{PROJECTS}&per_page=50&page=2&search=har+v%26&search_namespaces=true");
    internet.say(
        &second,
        200,
        &[("x-next-page", "")],
        &project("sam/harvest"),
    );

    let found = |name: &str| {
        let address = format!("https://git.example.com/{name}");

        vec![(name.to_owned(), address)]
    };
    assert_eq!(
        names(list(&orion, Forge::GitLab, "", None).await),
        (found("studio/harbour"), Some("2".to_owned()))
    );
    assert_eq!(
        names(list(&orion, Forge::GitLab, " har v& ", Some("2")).await),
        (found("sam/harvest"), None)
    );
}

#[tokio::test]
async fn github_is_read_until_enough_repositories_match() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    let next = [(
        "link",
        "<https://api.github.com/user/repos?page=9>; rel=\"next\"",
    )];
    for page in 1..=12 {
        let names = [format!("studio/part{page}"), format!("sam/Harvest{page}")];
        let body = json!(names.map(|name| json!({ "full_name": name })));
        let address = format!("{REPOSITORIES}&per_page=50&page={page}");
        let headers = if page < 12 { &next[..] } else { &[] };
        internet.say(&address, 200, headers, &body.to_string());
    }

    let (found, next) = names(list(&orion, Forge::GitHub, "harvest", None).await);
    assert_eq!(found.len(), 10);
    let first = "https://github.com/sam/Harvest1".to_owned();
    assert_eq!(found[0], ("sam/Harvest1".to_owned(), first));
    assert_eq!(next.as_deref(), Some("11"));
    let (found, next) = names(list(&orion, Forge::GitHub, "harvest", next.as_deref()).await);
    assert_eq!((found.len(), next), (2, None));
}

#[tokio::test]
async fn a_list_without_permission_says_which_one_is_missing() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    internet.say(&format!("{PROJECTS}&per_page=50&page=1"), 403, &[], "{}");
    let reply = list(&orion, Forge::GitLab, "", None).await;
    let Reply::Failed { reason } = reply else {
        panic!("{reply:?}");
    };
    assert!(reason.contains("read_api"), "{reason}");
}
