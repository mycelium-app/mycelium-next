//! What a chat's group lets Git do at a server of the network, and what a person is asked.

use std::collections::BTreeSet;

use runtime_protocol::{
    git::{GitRef, PushRule},
    id::GitToolId,
    settings::Rule,
};
use runtime_proxy::messages::git::{ChangeKind, Direction, Files, Request};
use serde::{Deserialize, Serialize};

use crate::network::git::GitTarget;

const MAY_NOT_PUSH: &str = "This chat's group may not push here";

/// What decides whether an earlier answer covers a question.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GitQuestion {
    pub tool: GitToolId,
    /// Such as `sam/harvest`.
    pub repository: String,
    /// The branches that a chat may push to again once a person allowed it.
    pub once_for: BTreeSet<String>,
    /// Whether something in it is asked each time.
    pub is_asked_each_time: bool,
}

/// One command of Git at one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitUse {
    /// Also a clone.
    Fetch,
    Push {
        pushed: BTreeSet<GitRef>,
        deleted: BTreeSet<GitRef>,
        /// From `git push -o`.
        options: Vec<String>,
    },
    /// Large files, before the push that names them.
    Upload(Files, Option<GitRef>),
    /// What a push begins with.
    ListForPush,
}

impl GitUse {
    pub fn direction(&self) -> Direction {
        match self {
            Self::Fetch => Direction::Fetch,
            Self::Push { .. } | Self::Upload(..) | Self::ListForPush => Direction::Push,
        }
    }

    pub fn of(request: &Request) -> Self {
        match request {
            Request::ListForFetch | Request::Fetch { .. } | Request::DownloadFiles(_) => {
                Self::Fetch
            }
            Request::ListForPush => Self::ListForPush,
            Request::UploadFiles { files, reference } => Self::Upload(*files, reference.clone()),
            Request::Push(push) => {
                let refs = |is_deletion: bool| {
                    let changes = push.changes.iter();
                    let changes =
                        changes.filter(|it| (it.kind == ChangeKind::Delete) == is_deletion);
                    changes.map(|it| it.reference.clone()).collect()
                };
                Self::Push {
                    pushed: refs(false),
                    deleted: refs(true),
                    options: push.options.clone(),
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// Why, for Git to print.
    Denied(String),
    Ask {
        question: GitQuestion,
        title: String,
        description: String,
    },
}

/// A push that does several things needs all of them. A fetch that is denied goes on without
/// the login, so nobody may tell from the answer that the repository exists.
pub fn judge(target: &GitTarget, wanted: &GitUse) -> Verdict {
    let rules = target.rules;
    let repository = match &target.name {
        Some(name) => format!("{} at {name}", target.repository),
        None => target.repository.clone(),
    };
    let mut question = GitQuestion {
        tool: target.tool,
        repository: target.repository.clone(),
        once_for: BTreeSet::new(),
        is_asked_each_time: false,
    };
    let (pushed, deleted, options) = match wanted {
        GitUse::Fetch => {
            question.is_asked_each_time = true;
            return match rules.fetch {
                Rule::Allow => Verdict::Allowed,
                Rule::Deny => Verdict::Denied("Not allowed for this chat's group".to_owned()),
                Rule::Ask => Verdict::Ask {
                    question,
                    title: format!("Mycelium Runtime asks: may this chat read {repository}?"),
                    description: "It wants to clone or fetch the repository.".to_owned(),
                },
            };
        }
        GitUse::ListForPush if rules.push == PushRule::Deny && rules.delete == Rule::Deny => {
            return Verdict::Denied(MAY_NOT_PUSH.to_owned());
        }
        GitUse::ListForPush => return Verdict::Allowed,
        GitUse::Upload(files, reference) => {
            match reference {
                Some(GitRef::Branch(branch)) if rules.push == PushRule::AskOnceForBranch => {
                    question.once_for.insert(branch.clone());
                }
                _ => question.is_asked_each_time = true,
            }

            return match rules.push {
                PushRule::Allow => Verdict::Allowed,
                PushRule::Deny => Verdict::Denied(MAY_NOT_PUSH.to_owned()),
                PushRule::AskOnceForBranch | PushRule::Ask => Verdict::Ask {
                    title: format!(
                        "Mycelium Runtime asks: may this chat upload files to {repository}?"
                    ),
                    description: {
                        let files = match files.count {
                            1 => "1 large file".to_owned(),
                            count => format!("{count} large files"),
                        };
                        let to = reference.iter().cloned().collect();
                        let mut lines = vec![format!("It is {files}, for a push that follows.")];
                        lines.extend(lines_of(&to, ""));
                        lines.extend(note_of_once(&question.once_for));
                        lines.join("\n\n")
                    },
                    question,
                },
            };
        }
        GitUse::Push {
            pushed,
            deleted,
            options,
        } => (pushed, deleted, options),
    };
    if !pushed.is_empty() && rules.push == PushRule::Deny {
        return Verdict::Denied(MAY_NOT_PUSH.to_owned());
    }

    if !deleted.is_empty() && rules.delete == Rule::Deny {
        return Verdict::Denied(
            "This chat's group may not delete branches or tags here".to_owned(),
        );
    }

    for wanted in pushed {
        match (rules.push, wanted) {
            (PushRule::Allow | PushRule::Deny, _) => {}
            (PushRule::AskOnceForBranch, GitRef::Branch(branch)) => {
                question.once_for.insert(branch.clone());
            }
            (PushRule::AskOnceForBranch | PushRule::Ask, _) => question.is_asked_each_time = true,
        }
    }

    question.is_asked_each_time |= !deleted.is_empty() && rules.delete == Rule::Ask;
    let asks_before_a_push = !matches!(rules.push, PushRule::Allow | PushRule::Deny);
    question.is_asked_each_time |= !options.is_empty() && asks_before_a_push;
    if question.once_for.is_empty() && !question.is_asked_each_time {
        return Verdict::Allowed;
    }

    let act = match (pushed.is_empty(), deleted.is_empty()) {
        (_, true) => "push to",
        (true, false) => "delete from",
        (false, false) => "push to and delete from",
    };
    let mut lines = lines_of(pushed, "");
    lines.extend(lines_of(deleted, "Deletes "));
    if !options.is_empty() {
        lines.push(format!("Options for the server: {}", options.join(", ")));
    }

    lines.extend(note_of_once(&question.once_for));
    Verdict::Ask {
        question,
        title: format!("Mycelium Runtime asks: may this chat {act} {repository}?"),
        description: lines.join("\n\n"),
    }
}

fn note_of_once(branches: &BTreeSet<String>) -> Option<String> {
    let names: Vec<_> = branches.iter().map(String::as_str).collect();
    let names = names.join(", ");
    (!names.is_empty())
        .then(|| format!("If you allow it, this chat can push to {names} again without asking."))
}

fn lines_of(refs: &BTreeSet<GitRef>, act: &str) -> Vec<String> {
    let names = |choose: fn(&GitRef) -> Option<&str>| {
        let names: Vec<_> = refs.iter().filter_map(choose).collect();
        names.join(", ")
    };
    let kinds = [
        (
            "Branches",
            names(|it| match it {
                GitRef::Branch(name) => Some(name),
                _ => None,
            }),
        ),
        (
            "Tags",
            names(|it| match it {
                GitRef::Tag(name) => Some(name),
                _ => None,
            }),
        ),
        (
            "Other references",
            names(|it| match it {
                GitRef::Other(name) => Some(name),
                _ => None,
            }),
        ),
    ];
    let named = kinds.into_iter().filter(|(_, names)| !names.is_empty());
    named
        .map(|(kind, names)| match act {
            "" => format!("{kind}: {names}"),
            _ => format!("{act}{}: {names}", kind.to_lowercase()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use runtime_protocol::git::GitRules;

    use super::*;

    const HARVEST: &str = "sam/harvest";

    fn branch(name: &str) -> GitRef {
        GitRef::Branch(name.to_owned())
    }

    fn push(
        pushed: impl IntoIterator<Item = GitRef>,
        deleted: impl IntoIterator<Item = GitRef>,
    ) -> GitUse {
        GitUse::Push {
            pushed: pushed.into_iter().collect(),
            deleted: deleted.into_iter().collect(),
            options: Vec::new(),
        }
    }

    fn at_harvest(rules: GitRules, name: Option<&str>) -> GitTarget {
        GitTarget {
            tool: GitToolId::generate(),
            rules,
            repository: HARVEST.to_owned(),
            name: name.map(ToOwned::to_owned),
            called: name.unwrap_or("git.example.com").to_owned(),
        }
    }

    fn asked(rules: GitRules, wanted: &GitUse) -> (GitQuestion, String) {
        match judge(&at_harvest(rules, None), wanted) {
            Verdict::Ask {
                question,
                description,
                ..
            } => (question, description),
            verdict => panic!("expected a question, got {verdict:?}"),
        }
    }

    #[test]
    fn a_question_names_a_tool_that_has_a_name() {
        let rules = GitRules {
            fetch: Rule::Ask,
            push: PushRule::Ask,
            delete: Rule::Ask,
        };
        let title = |name, wanted: &GitUse| match judge(&at_harvest(rules, name), wanted) {
            Verdict::Ask {
                question, title, ..
            } => {
                assert_eq!(question.repository, HARVEST);
                title
            }
            verdict => panic!("expected a question, got {verdict:?}"),
        };

        let to_main = push([branch("main")], []);
        let named = Some("Willow GitLab");
        assert_eq!(
            title(named, &to_main),
            "Mycelium Runtime asks: may this chat push to sam/harvest at Willow GitLab?"
        );
        assert_eq!(
            title(named, &GitUse::Fetch),
            "Mycelium Runtime asks: may this chat read sam/harvest at Willow GitLab?"
        );
        assert_eq!(
            title(None, &to_main),
            "Mycelium Runtime asks: may this chat push to sam/harvest?"
        );
    }

    #[test]
    fn a_push_needs_everything_that_it_does() {
        let rules = GitRules {
            fetch: Rule::Allow,
            push: PushRule::Allow,
            delete: Rule::Deny,
        };
        let judged = |wanted| judge(&at_harvest(rules, None), &wanted);
        assert_eq!(judged(push([branch("main")], [])), Verdict::Allowed);
        let both = judged(push([branch("main")], [branch("old")]));
        assert!(matches!(both, Verdict::Denied(_)));
        let may_only_delete = GitRules {
            push: PushRule::Deny,
            delete: Rule::Allow,
            ..rules
        };
        let both = push([branch("main")], [branch("old")]);
        let both = judge(&at_harvest(may_only_delete, None), &both);
        assert!(matches!(both, Verdict::Denied(_)));
    }

    #[test]
    fn only_branches_are_asked_once_and_the_card_names_all_that_happens() {
        let rules = GitRules {
            fetch: Rule::Allow,
            push: PushRule::AskOnceForBranch,
            delete: Rule::Ask,
        };
        let (question, _) = asked(rules, &push([branch("main")], []));
        assert_eq!(question.once_for, BTreeSet::from(["main".to_owned()]));
        assert!(!question.is_asked_each_time);

        let tag = GitRef::Tag("v1".to_owned());
        let (question, card) = asked(rules, &push([branch("main"), tag], [branch("old")]));
        assert!(question.is_asked_each_time);
        for line in ["Branches: main", "Tags: v1", "Deletes branches: old"] {
            assert!(card.contains(line), "{card}");
        }
    }
}
