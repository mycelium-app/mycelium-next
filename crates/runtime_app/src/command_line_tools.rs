//! What the app knows of command-line tools: rules to start from, and how to sign in.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use runtime_protocol::settings::{
    CommandRule, FolderUse, Login, LoginSource, RequestRule, Rule, Runner, TokenLogin,
};

const GITHUB_SITE: &str = "api.github.com";

/// A set of rules that comes with the app, and the command to look at first.
pub struct Tool {
    pub name: &'static str,
    pub command: &'static str,
    pub commands: fn() -> BTreeMap<String, CommandRule>,
}

pub const TOOLS: [Tool; 2] = [
    Tool {
        name: "GitHub",
        command: "gh",
        commands: github,
    },
    Tool {
        name: "Terraform",
        command: "terraform",
        commands: terraform,
    },
];

fn github() -> BTreeMap<String, CommandRule> {
    let login = TokenLogin {
        source: LoginSource::Command(words(&["gh", "auth", "token"])),
        variable: "GH_TOKEN".to_owned(),
        address: format!("https://{GITHUB_SITE}"),
        header: "Authorization".to_owned(),
        format: "token {}".to_owned(),
        requests: vec![
            requests("GET", "/**", Rule::Allow),
            requests("POST", "/graphql", Rule::Ask),
        ],
        other_requests: Rule::Deny,
    };
    BTreeMap::from([("gh".to_owned(), by_agent(Some(Login::Token(login))))])
}

fn terraform() -> BTreeMap<String, CommandRule> {
    let variable = "TF_TOKEN_app_terraform_io".to_owned();
    let login = TokenLogin {
        source: LoginSource::Variable(variable.clone()),
        variable,
        address: "https://app.terraform.io".to_owned(),
        header: "Authorization".to_owned(),
        format: "Bearer {}".to_owned(),
        requests: vec![requests("GET", "/**", Rule::Allow)],
        other_requests: Rule::Ask,
    };
    BTreeMap::from([("terraform".to_owned(), by_agent(Some(Login::Token(login))))])
}

/// The command that signs in to `site` with the tool that `token_command` runs. `None` for
/// a tool whose sign-in the app does not know.
pub fn sign_in_command(token_command: &[String], site: &str) -> Option<String> {
    let program = Path::new(token_command.first()?).file_name()?.to_str()?;
    let usual_site = match program {
        "gh" => GITHUB_SITE,
        "glab" => "gitlab.com",
        _ => return None,
    };
    let command = format!("{program} auth login");
    if site.is_empty() || site == usual_site {
        return Some(command);
    }

    Some(format!("{command} --hostname {site}"))
}

/// A command that the agent runs in the chat's folder, and that reaches nothing.
pub fn by_agent(login: Option<Login>) -> CommandRule {
    CommandRule {
        program: None,
        run_by: BTreeSet::from([Runner::Agent]),
        chat_folder: Some(FolderUse::Change),
        folders: BTreeMap::new(),
        sites: BTreeSet::new(),
        environment: BTreeSet::new(),
        login,
    }
}

fn words(words: &[&str]) -> Vec<String> {
    words.iter().copied().map(str::to_owned).collect()
}

fn requests(method: &str, path: &str, rule: Rule) -> RequestRule {
    RequestRule {
        method: method.to_owned(),
        path: path.to_owned(),
        rule,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_in_names_a_site_only_if_it_is_not_the_usual_one() {
        for (program, site, command) in [
            ("gh", "api.github.com", "gh auth login"),
            ("gh", "", "gh auth login"),
            ("/opt/atlas/bin/glab", "gitlab.com", "glab auth login"),
            (
                "glab",
                "gitlab.example.com",
                "glab auth login --hostname gitlab.example.com",
            ),
        ] {
            let line = words(&[program, "auth", "token"]);

            let signs_in = sign_in_command(&line, site);

            assert_eq!(signs_in.as_deref(), Some(command), "{program} {site}");
        }
    }

    #[test]
    fn the_sign_in_of_another_tool_is_not_known() {
        assert_eq!(sign_in_command(&words(&["terraform"]), ""), None);
        assert_eq!(sign_in_command(&[], ""), None);
    }
}
