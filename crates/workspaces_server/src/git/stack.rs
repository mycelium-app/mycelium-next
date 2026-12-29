use std::collections::{HashMap, HashSet};

use workspaces_protocol::git::StackBranch;

use super::{Git, GitError};

/// Branches that build on each other, as git-town and other tools note them in
/// `git-town-branch.<name>.parent`.
pub(super) struct Shape {
    pub main: String,
    /// From the one on the main branch upwards.
    pub branches: Vec<String>,
    pub parents: HashMap<String, String>,
}

impl Git {
    pub(super) async fn stack(&self) -> Result<Vec<StackBranch>, GitError> {
        let current = self.branch().await?;
        let Some(shape) = self.shape(current.as_deref()).await? else {
            return Ok(Vec::new());
        };
        let mut stack = Vec::new();
        for name in shape.branches.iter().rev() {
            let parent = &shape.parents[name];
            let is_synced = self.contains(name, parent).await?;
            stack.push(StackBranch {
                name: name.clone(),
                is_current: current.as_ref() == Some(name),
                is_main: false,
                is_pushed: self.is_pushed(name).await?,
                needs_sync: !is_synced,
            });
        }

        stack.push(StackBranch {
            is_current: current.as_ref() == Some(&shape.main),
            is_pushed: self.is_pushed(&shape.main).await?,
            name: shape.main,
            is_main: true,
            needs_sync: false,
        });
        Ok(stack)
    }

    /// `None` in a repository without a commit.
    pub(super) async fn shape(&self, current: Option<&str>) -> Result<Option<Shape>, GitError> {
        let list = ["for-each-ref", "--format=%(refname:lstrip=2)", "refs/heads"];
        let names = self.run(&list).await?.text();
        let names: HashSet<&str> = names.lines().collect();
        let Some(main) = self.main_branch(&names).await? else {
            return Ok(None);
        };

        let list = [
            "config",
            "-z",
            "--get-regexp",
            r"^git-town-branch\..*\.parent$",
        ];
        let noted = self.try_run(&list, &[]).await?;
        let mut parents: HashMap<String, String> = noted
            .fields()
            .iter()
            .filter_map(|line| {
                let (key, parent) = line.split_once('\n')?;
                let name = key.strip_prefix("git-town-branch.")?;
                Some((name.strip_suffix(".parent")?, parent))
            })
            .filter(|(name, parent)| {
                *name != main && names.contains(name) && names.contains(parent)
            })
            .map(|(name, parent)| (name.to_owned(), parent.to_owned()))
            .collect();

        let mut branches = Vec::new();
        if let Some(current) = current.filter(|current| *current != main) {
            let mut below = current.to_owned();
            while below != main && !branches.contains(&below) {
                let parent = parents.entry(below.clone()).or_insert_with(|| main.clone());
                let parent = parent.clone();
                branches.push(below);
                below = parent;
            }

            branches.reverse();
            add_above(current, &parents, &mut branches);
        }

        Ok(Some(Shape {
            main,
            branches,
            parents,
        }))
    }

    async fn main_branch(&self, names: &HashSet<&str>) -> Result<Option<String>, GitError> {
        let chosen = self.ask(&["config", "git-town.main-branch"]).await?;
        let of_server = self
            .ask(&[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ])
            .await?;
        let of_server = of_server.map(|name| name.trim_start_matches("origin/").to_owned());
        let usual = ["main", "master"].map(|name| Some(name.to_owned()));
        let mut candidates = [chosen, of_server].into_iter().chain(usual).flatten();
        Ok(candidates.find(|name| names.contains(name.as_str())))
    }

    async fn contains(&self, branch: &str, other: &str) -> Result<bool, GitError> {
        let (branch, other) = (full(branch), full(other));
        self.holds(&["merge-base", "--is-ancestor", &other, &branch])
            .await
    }

    /// Goes through the stack from the main branch upwards. A branch that
    /// conflicts stops it, and is left as it was.
    pub(super) async fn sync_stack(&self) -> Result<(), GitError> {
        let current = self.branch().await?.ok_or(GitError::NoBranch)?;
        let changes = ["status", "--porcelain", "--untracked-files=no"];
        if self.ask(&changes).await?.is_some() {
            return Err(GitError::Uncommitted);
        }

        let Some(shape) = self.shape(Some(&current)).await? else {
            return Ok(());
        };
        let mut before = HashMap::new();
        for name in shape.branches.iter().chain([&shape.main]) {
            let commit = self.run(&["rev-parse", "--verify", &full(name)]).await?;
            before.insert(name, commit.text());
        }

        let mut result = Ok(());
        for name in &shape.branches {
            let parent = &shape.parents[name];
            if self.contains(name, parent).await? {
                continue;
            }

            let forked_at = self
                .run(&["merge-base", &before[parent], &full(name)])
                .await?
                .text();
            let onto = full(parent);
            let rebase = ["rebase", "--quiet", "--onto", &onto, &forked_at, name];
            let output = self.try_run(&rebase, &[]).await?;
            if output.code != 0 {
                let had_started = self.holds(&["rebase", "--abort"]).await?;
                result = Err(if had_started {
                    GitError::StackConflict(name.clone())
                } else {
                    output.refusal()
                });
                break;
            }
        }

        self.run(&["switch", "--quiet", "--no-guess", &current])
            .await?;
        result
    }
}

/// Adds the branches on top of `name`, each before those on top of it.
fn add_above(name: &str, parents: &HashMap<String, String>, branches: &mut Vec<String>) {
    let mut above: Vec<&String> = parents
        .iter()
        .filter(|(_, parent)| *parent == name)
        .map(|(above, _)| above)
        .collect();
    above.sort();
    for name in above {
        if !branches.contains(name) {
            branches.push(name.clone());
            add_above(name, parents, branches);
        }
    }
}

pub(super) fn full(branch: &str) -> String {
    format!("refs/heads/{branch}")
}
