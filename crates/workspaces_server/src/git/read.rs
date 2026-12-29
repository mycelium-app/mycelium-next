use std::collections::{HashMap, HashSet};

use runtime_protocol::id::Timestamp;
use workspaces_protocol::{
    git::{
        Branch, ChangedFile, CommitSummary, FileChange, FileDiff, HistoryOf, Reply, Repository,
        Side,
    },
    record::WalkthroughScope,
};

use super::{
    Git, GitError, exactly,
    parse::{self, Patch},
};

/// Whatever the person set for their own diffs.
const PLAIN_DIFF: [&str; 8] = [
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--find-renames",
    "--unified=3",
    "--inter-hunk-context=0",
];

const MOST_LINES_OF_FILE: usize = 3_000;
const MOST_LINE_BYTES: usize = 2_000;
const MOST_BYTES: usize = 400_000;
const MOST_NEW_FILES: usize = 200;
const MOST_COMMITS: u32 = 500;

/// Enough of a repository to notice that it has changed.
pub struct Look {
    pub state: Vec<u8>,
    /// From the folder that Git runs in.
    pub changed_files: Vec<String>,
}

impl Git {
    pub(super) async fn repository(&self) -> Result<Repository, GitError> {
        let status = [
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ];
        let staged = ["diff", "--numstat", "-z", "--find-renames", "--cached"];
        let unstaged = ["diff", "--numstat", "-z"];
        let last = ["log", "-1", "--format=%s"];
        let on_server = [
            "for-each-ref",
            "--count=1",
            "--contains=HEAD",
            "--format=%(refname)",
            "refs/remotes",
        ];
        let (status, staged, unstaged, last, on_server) = tokio::try_join!(
            self.run(&status),
            self.run(&staged),
            self.run(&unstaged),
            self.ask(&last),
            self.ask(&on_server),
        )?;

        let mut repository = parse::status(&status.fields());
        parse::count_lines(&mut repository.staged, &staged.fields());
        parse::count_lines(&mut repository.unstaged, &unstaged.fields());
        self.count_new_files(&mut repository.unstaged).await?;
        repository.can_undo = last.is_some() && on_server.is_none();
        repository.last_commit = last;
        Ok(repository)
    }

    /// Fails in a folder without a repository.
    pub async fn look(&self) -> Result<Look, GitError> {
        let status = ["status", "--porcelain=v2", "--branch", "-z"];
        let refs = ["for-each-ref", "--format=%(objectname) %(refname)"];
        let changed = [
            "ls-files",
            "-z",
            "--modified",
            "--others",
            "--exclude-standard",
        ];
        let (status, refs, changed) =
            tokio::try_join!(self.run(&status), self.run(&refs), self.run(&changed))?;
        Ok(Look {
            state: [status.bytes, refs.bytes].concat(),
            changed_files: changed.fields(),
        })
    }

    /// `git diff` leaves files out that Git does not know yet.
    async fn count_new_files(&self, files: &mut [ChangedFile]) -> Result<(), GitError> {
        let new = files
            .iter_mut()
            .filter(|file| file.change == FileChange::Added && file.added.is_none());
        let mut new: Vec<&mut ChangedFile> = new.take(MOST_NEW_FILES).collect();
        if new.is_empty() {
            return Ok(());
        }

        let count = [
            "grep",
            "--untracked",
            "--full-name",
            "--count",
            "-I",
            "-z",
            "-e",
            "",
            "--",
        ];
        let mut arguments: Vec<String> = count.map(str::to_owned).to_vec();
        arguments.extend(new.iter().map(|file| exactly(&file.path)));
        let output = self.try_run(&arguments, &[]).await?;
        let text = String::from_utf8_lossy(&output.bytes);
        let counts: HashMap<&str, u32> = text
            .lines()
            .filter_map(|line| {
                let (path, count) = line.split_once('\0')?;
                Some((path, count.parse().ok()?))
            })
            .collect();
        for file in &mut new {
            file.added = counts.get(file.path.as_str()).copied();
            file.removed = file.added.map(|_| 0);
        }

        Ok(())
    }

    pub(super) async fn diff(&self, path: &str, side: Side) -> Result<FileDiff, GitError> {
        let (_, patch) = self.patch(path, side).await?;
        let mut diffs = shorten(patch.map(|patch| patch.diff).into_iter().collect());
        let nothing = FileDiff {
            path: path.to_owned(),
            old_path: None,
            hunks: Vec::new(),
            is_cut: false,
            is_binary: false,
        };
        Ok(diffs.pop().unwrap_or(nothing))
    }

    /// The change of one file, and the bytes that its places are in.
    pub(super) async fn patch(
        &self,
        path: &str,
        side: Side,
    ) -> Result<(Vec<u8>, Option<Patch>), GitError> {
        let mut paths = vec![exactly(path)];
        let mut options = vec!["diff"];
        options.extend(PLAIN_DIFF);
        match side {
            Side::Staged => {
                options.push("--cached");
                let old_path = self.old_path(path).await?;
                paths.extend(old_path.map(|path| exactly(&path)));
            }
            Side::Unstaged => {
                if self.new_files(&paths).await?.contains(path) {
                    return self.new_file(path).await;
                }
            }
        }

        let mut arguments: Vec<String> = options.into_iter().map(str::to_owned).collect();
        arguments.push("--".to_owned());
        arguments.extend(paths);
        let output = self.run(&arguments).await?;
        let mut patches = parse::patches(&output.bytes).into_iter();
        let patch = patches.find(|patch| patch.diff.path == path);
        Ok((output.bytes, patch))
    }

    async fn old_path(&self, path: &str) -> Result<Option<String>, GitError> {
        let names = [
            "diff",
            "--cached",
            "--find-renames",
            "--diff-filter=R",
            "--name-status",
            "-z",
        ];
        let fields = self.run(&names).await?.fields();
        let (renames, _) = fields.as_chunks();
        let rename = renames.iter().find(|[_, _, new]| new == path);
        Ok(rename.map(|[_, old, _]| old.clone()))
    }

    /// Which of the files Git does not know yet. No paths is all of them.
    pub(super) async fn new_files(&self, paths: &[String]) -> Result<HashSet<String>, GitError> {
        let list = [
            "ls-files",
            "-z",
            "--others",
            "--exclude-standard",
            "--full-name",
            "--",
        ];
        let mut arguments: Vec<String> = list.map(str::to_owned).to_vec();
        if paths.is_empty() {
            arguments.push(":/".to_owned());
        }

        arguments.extend_from_slice(paths);
        let output = self.run(&arguments).await?;
        Ok(output.fields().into_iter().collect())
    }

    async fn new_file(&self, path: &str) -> Result<(Vec<u8>, Option<Patch>), GitError> {
        let to_top = self.ask(&["rev-parse", "--show-cdup"]).await?;
        let here = format!("{}{path}", to_top.unwrap_or_default());
        let mut arguments = vec!["diff", "--no-index"];
        arguments.extend(PLAIN_DIFF);
        arguments.extend(["--", "/dev/null", &here]);
        let output = self.try_run(&arguments, &[]).await?;
        let has_failed = output.code > 1;
        if has_failed {
            return Err(output.refusal());
        }

        let mut patch = parse::patches(&output.bytes).into_iter().next();
        if let Some(patch) = &mut patch {
            path.clone_into(&mut patch.diff.path);
        }

        Ok((output.bytes, patch))
    }

    pub(super) async fn diff_all(
        &self,
        scope: &WalkthroughScope,
    ) -> Result<Vec<FileDiff>, GitError> {
        let mut arguments = vec!["diff"];
        arguments.extend(PLAIN_DIFF);
        let base;
        match scope {
            WalkthroughScope::Commit(commit) => return self.show_commit(commit).await,
            WalkthroughScope::Staged => arguments.push("--cached"),
            WalkthroughScope::Uncommitted => {
                base = self.last_commit_or_nothing().await?;
                arguments.push(&base);
            }
            WalkthroughScope::Branch(branch) => {
                base = format!("{branch}...HEAD");
                arguments.extend(["--end-of-options", &base]);
            }
        }

        arguments.push("--");
        let output = self.run(&arguments).await?;
        let mut diffs = only_diffs(parse::patches(&output.bytes));
        if *scope == WalkthroughScope::Uncommitted {
            let mut new: Vec<String> = self.new_files(&[]).await?.into_iter().collect();
            new.sort();
            for path in new.iter().take(MOST_NEW_FILES) {
                let (_, patch) = self.new_file(path).await?;
                diffs.extend(patch.map(|patch| patch.diff));
            }
        }

        Ok(shorten(diffs))
    }

    /// Before the first commit, everything is compared with an empty folder.
    async fn last_commit_or_nothing(&self) -> Result<String, GitError> {
        let head = self.ask(&["rev-parse", "--verify", "--quiet", "HEAD"]);
        if let Some(head) = head.await? {
            return Ok(head);
        }

        let empty = self.try_run(&["hash-object", "-t", "tree", "--stdin"], &[]);
        Ok(empty.await?.text())
    }

    pub(super) async fn show_commit(&self, commit: &str) -> Result<Vec<FileDiff>, GitError> {
        let mut arguments = vec!["show", "--format=", "--first-parent", "-m"];
        arguments.extend(PLAIN_DIFF);
        arguments.extend(["--end-of-options", commit, "--"]);
        let output = self.run(&arguments).await?;
        Ok(shorten(only_diffs(parse::patches(&output.bytes))))
    }

    pub(super) async fn history(
        &self,
        of: HistoryOf,
        skip: u32,
        limit: u32,
    ) -> Result<Reply, GitError> {
        let nothing = Reply::Commits {
            commits: Vec::new(),
            has_more: false,
        };
        if of == HistoryOf::CurrentBranch
            && !self.holds(&["rev-parse", "-q", "--verify", "HEAD"]).await?
        {
            return Ok(nothing);
        }

        let limit = limit.clamp(1, MOST_COMMITS);
        let skip = format!("--skip={skip}");
        let count = format!("--max-count={}", limit + 1);
        let mut arguments = vec![
            "log",
            "-z",
            "--date-order",
            "--decorate=short",
            "--format=%H%x1f%P%x1f%s%x1f%an%x1f%ae%x1f%ct%x1f%D",
            &skip,
            &count,
        ];
        match of {
            HistoryOf::CurrentBranch => arguments.push("HEAD"),
            HistoryOf::AllBranches => arguments.extend(["--exclude=refs/stash", "--all"]),
        }

        arguments.push("--");
        let me = self.ask(&["config", "user.email"]).await?;
        let fields = self.run(&arguments).await?.fields();
        let commits = fields.iter().filter_map(|line| commit(line, me.as_deref()));
        let mut commits: Vec<CommitSummary> = commits.collect();
        let has_more = commits.len() > limit as usize;
        commits.truncate(limit as usize);
        Ok(Reply::Commits { commits, has_more })
    }

    /// The branches of the server that are also on this machine are left out.
    pub(super) async fn branches(&self) -> Result<Vec<Branch>, GitError> {
        let list = [
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%00%(symref)%00%(HEAD)%00%(committerdate:unix)%00%(subject)",
            "refs/heads",
            "refs/remotes",
        ];
        let text = self.run(&list).await?.text();
        let branches: Vec<Branch> = text.lines().filter_map(branch).collect();
        let here: HashSet<&str> = branches
            .iter()
            .filter(|branch| !branch.is_remote)
            .map(|branch| branch.name.as_str())
            .collect();
        let is_shown = |branch: &&Branch| {
            let name = branch.name.split_once('/').map(|(_, name)| name);
            !(branch.is_remote && name.is_some_and(|name| here.contains(name)))
        };
        Ok(branches.iter().filter(is_shown).cloned().collect())
    }
}

fn commit(line: &str, me: Option<&str>) -> Option<CommitSummary> {
    let fields: Vec<&str> = line.split('\x1f').collect();
    let [id, parents, title, author, email, at, refs] = fields[..] else {
        return None;
    };
    let refs = refs
        .split(", ")
        .map(|name| {
            name.trim_start_matches("HEAD -> ")
                .trim_start_matches("tag: ")
        })
        .filter(|name| !name.is_empty() && *name != "HEAD" && !name.ends_with("/HEAD"));
    Some(CommitSummary {
        id: id.to_owned(),
        parents: parents.split_whitespace().map(str::to_owned).collect(),
        title: title.to_owned(),
        author: author.to_owned(),
        is_own: Some(email) == me,
        at: seconds(at)?,
        refs: refs.map(str::to_owned).collect(),
    })
}

fn branch(line: &str) -> Option<Branch> {
    let fields: Vec<&str> = line.splitn(5, '\0').collect();
    let [name, points_to, current, at, title] = fields[..] else {
        return None;
    };
    if !points_to.is_empty() {
        return None;
    }

    let remote = name.strip_prefix("refs/remotes/");
    Some(Branch {
        name: remote
            .or_else(|| name.strip_prefix("refs/heads/"))?
            .to_owned(),
        is_remote: remote.is_some(),
        is_current: current == "*",
        at: seconds(at)?,
        title: title.to_owned(),
    })
}

fn seconds(text: &str) -> Option<Timestamp> {
    let seconds: u64 = text.parse().ok()?;
    Some(Timestamp(seconds * 1_000))
}

fn only_diffs(patches: Vec<Patch>) -> Vec<FileDiff> {
    patches.into_iter().map(|patch| patch.diff).collect()
}

/// Keeps the diffs small enough for one message.
fn shorten(mut diffs: Vec<FileDiff>) -> Vec<FileDiff> {
    let mut bytes_left = MOST_BYTES;
    for diff in &mut diffs {
        let mut lines_left = MOST_LINES_OF_FILE;
        for hunk in &mut diff.hunks {
            let mut kept = 0;
            for line in &mut hunk.lines {
                if line.text.len() > MOST_LINE_BYTES {
                    let end = line.text.floor_char_boundary(MOST_LINE_BYTES);
                    line.text.truncate(end);
                    diff.is_cut = true;
                }

                let fits = lines_left > 0 && bytes_left >= line.text.len();
                if !fits {
                    break;
                }

                lines_left -= 1;
                bytes_left -= line.text.len();
                kept += 1;
            }

            if kept < hunk.lines.len() {
                hunk.lines.truncate(kept);
                diff.is_cut = true;
                lines_left = 0;
            }
        }

        diff.hunks.retain(|hunk| !hunk.lines.is_empty());
    }

    diffs
}
