#![allow(clippy::unwrap_used)]

mod support;

use std::{fs, sync::Arc};

use futures_util::FutureExt;
use support::{
    Folder, numbers,
    site::{Site, Speaks},
};
use tokio::sync::oneshot;
use workspaces_protocol::{
    git::{
        Commit, FileChange, FileDiff, HistoryOf, LineKind, OutOfReach, PullRequest,
        PullRequestState, Reply, Request, Side, StackBranch, State,
    },
    record::WalkthroughScope,
};
use workspaces_server::git::{Git, GitError, Prepare};

fn paths(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

fn message(message: &str) -> Commit {
    Commit {
        message: message.to_owned(),
        amend: false,
        sign_off: false,
        skip_hooks: false,
        push: false,
    }
}

async fn diff(folder: &Folder, path: &str, side: Side) -> FileDiff {
    let request = Request::Diff {
        path: path.to_owned(),
        side,
    };
    match folder.ask(request).await.unwrap() {
        Reply::Diff(diff) => diff,
        other => panic!("not a diff: {other:?}"),
    }
}

fn changes(diff: &FileDiff) -> Vec<(LineKind, &str)> {
    let lines = diff.hunks.iter().flat_map(|hunk| &hunk.lines);
    lines
        .filter(|line| line.kind != LineKind::Same)
        .map(|line| (line.kind, line.text.as_str()))
        .collect()
}

#[tokio::test]
async fn a_plain_folder_has_no_repository() {
    let folder = Folder::empty();

    let reply = folder.ask(Request::Read).await.unwrap();

    assert_eq!(reply, Reply::State(State::NoRepository));
}

#[tokio::test]
async fn a_repository_without_a_commit_can_be_used() {
    let folder = Folder::empty();
    folder.git(&["init", "--quiet", "--initial-branch=main"]);
    folder.write("one.txt", "one\n");

    let state = folder.state_after(Request::StageAll).await;
    assert_eq!(state.branch.as_deref(), Some("main"));
    assert_eq!(state.last_commit, None);
    assert_eq!(state.staged[0].added, Some(1));

    let state = folder
        .state_after(Request::Unstage {
            paths: paths(&["one.txt"]),
        })
        .await;
    assert!(state.staged.is_empty());
    assert_eq!(state.unstaged[0].change, FileChange::Added);

    let history = Request::History {
        of: HistoryOf::CurrentBranch,
        skip: 0,
        limit: 10,
    };
    let Reply::Commits { commits, .. } = folder.ask(history).await.unwrap() else {
        panic!("not a history");
    };
    assert!(commits.is_empty());
}

#[tokio::test]
async fn both_sides_are_listed_with_their_numbers_of_lines() {
    let folder = Folder::repository();
    folder.write("list.txt", &numbers(1..=22));
    folder.git(&["add", "list.txt"]);
    folder.write("list.txt", &numbers(2..=22));
    folder.write("notes/new one.txt", "a\nb\nc\n");
    folder.write("photo.bin", "\0\u{1}\0");

    let state = folder.state_after(Request::Read).await;

    let staged = &state.staged[0];
    assert_eq!((staged.added, staged.removed), (Some(2), Some(0)));
    let unstaged: Vec<_> = state
        .unstaged
        .iter()
        .map(|file| (file.path.as_str(), file.change, file.added, file.removed))
        .collect();
    assert_eq!(
        unstaged,
        [
            ("list.txt", FileChange::Changed, Some(0), Some(1)),
            ("notes/new one.txt", FileChange::Added, Some(3), Some(0)),
            ("photo.bin", FileChange::Added, None, None),
        ]
    );
    assert_eq!(state.last_commit.as_deref(), Some("Add a list"));
}

#[tokio::test]
async fn a_renamed_file_is_one_change() {
    let folder = Folder::repository();
    folder.git(&["mv", "list.txt", "numbers.txt"]);
    folder.write("numbers.txt", &numbers(1..=21));

    let state = folder.state_after(Request::StageAll).await;
    assert_eq!(state.staged.len(), 1);
    assert_eq!(state.staged[0].change, FileChange::Renamed);
    assert_eq!(state.staged[0].old_path.as_deref(), Some("list.txt"));
    assert_eq!(state.staged[0].added, Some(1));

    let diff = diff(&folder, "numbers.txt", Side::Staged).await;
    assert_eq!(diff.old_path.as_deref(), Some("list.txt"));
    assert_eq!(changes(&diff), [(LineKind::Added, "21")]);
}

#[tokio::test]
async fn names_with_quotes_and_tabs_are_read() {
    let folder = Folder::repository();
    let name = "a \"b\"\tä.txt";
    folder.write(name, "one\n");

    let state = folder.state_after(Request::StageAll).await;
    assert_eq!(state.staged[0].path, name);

    let diff = diff(&folder, name, Side::Staged).await;
    assert_eq!(changes(&diff), [(LineKind::Added, "one")]);
}

#[tokio::test]
async fn one_hunk_is_staged_and_taken_back() {
    let folder = Folder::repository();
    let changed = numbers(1..=20)
        .replace("\n2\n", "\ntwo\n")
        .replace("\n19\n", "\nnineteen\n");
    folder.write("list.txt", &changed);
    let unstaged = diff(&folder, "list.txt", Side::Unstaged).await;
    assert_eq!(unstaged.hunks.len(), 2);

    let move_last = |side, diff: &FileDiff| Request::MoveHunk {
        path: "list.txt".to_owned(),
        side,
        hunk: diff.hunks.last().unwrap().clone(),
    };
    folder
        .state_after(move_last(Side::Unstaged, &unstaged))
        .await;
    let staged = diff(&folder, "list.txt", Side::Staged).await;
    assert_eq!(
        changes(&staged),
        [(LineKind::Removed, "19"), (LineKind::Added, "nineteen")]
    );
    assert_eq!(folder.read("list.txt"), changed);

    let state = folder.state_after(move_last(Side::Staged, &staged)).await;
    assert!(state.staged.is_empty());
}

#[tokio::test]
async fn a_hunk_of_a_file_that_changed_since_is_refused() {
    let folder = Folder::repository();
    folder.write("list.txt", &numbers(1..=21));
    let seen = diff(&folder, "list.txt", Side::Unstaged).await;
    folder.write("list.txt", &numbers(1..=22));

    let request = Request::MoveHunk {
        path: "list.txt".to_owned(),
        side: Side::Unstaged,
        hunk: seen.hunks[0].clone(),
    };
    let result = folder.ask(request).await;

    assert!(matches!(result, Err(GitError::FileChanged)));
}

#[tokio::test]
async fn a_hunk_without_a_last_line_end_is_staged() {
    let folder = Folder::repository();
    folder.write("list.txt", numbers(1..=21).trim_end());
    let unstaged = diff(&folder, "list.txt", Side::Unstaged).await;
    assert!(unstaged.hunks[0].lines.last().unwrap().ends_file);

    let request = Request::MoveHunk {
        path: "list.txt".to_owned(),
        side: Side::Unstaged,
        hunk: unstaged.hunks[0].clone(),
    };
    let state = folder.state_after(request).await;

    assert!(state.unstaged.is_empty());
}

#[tokio::test]
async fn discarding_keeps_what_is_staged_and_other_files() {
    let folder = Folder::repository();
    folder.write("list.txt", "staged\n");
    folder.git(&["add", "list.txt"]);
    folder.write("list.txt", "later\n");
    folder.write("new.txt", "new\n");
    folder.write("*.txt", "a name that looks like a pattern\n");

    folder
        .state_after(Request::Discard {
            paths: paths(&["list.txt", "*.txt"]),
        })
        .await;

    assert_eq!(folder.read("list.txt"), "staged\n");
    assert_eq!(folder.read("new.txt"), "new\n");
    assert!(!folder.path().join("*.txt").exists());
}

#[tokio::test]
async fn a_commit_can_be_amended_signed_off_and_undone() {
    let folder = Folder::repository();
    folder.write("list.txt", "changed\n");
    folder.git(&["add", "list.txt"]);
    folder
        .state_after(Request::Commit(message("Change the list")))
        .await;

    let amended = Commit {
        amend: true,
        sign_off: true,
        ..message("Shorten the list")
    };
    let state = folder.state_after(Request::Commit(amended)).await;
    assert_eq!(state.last_commit.as_deref(), Some("Shorten the list"));
    assert!(state.can_undo);
    let body = folder.git(&["log", "-1", "--format=%b"]);
    assert_eq!(body, "Signed-off-by: Sam <sam@example.com>");

    let state = folder.state_after(Request::UndoCommit).await;
    assert_eq!(state.last_commit.as_deref(), Some("Add a list"));
    assert_eq!(state.staged[0].path, "list.txt");
}

#[tokio::test]
async fn a_hook_can_refuse_a_commit_unless_it_is_skipped() {
    let folder = Folder::repository();
    folder.write(
        "hooks/pre-commit",
        "#!/bin/sh\necho Run the formatter >&2\nexit 1\n",
    );
    let hook = folder.path().join("hooks/pre-commit");
    fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    folder.git(&["config", "core.hooksPath", "hooks"]);
    folder.git(&["add", "--all"]);

    let refused = folder.ask(Request::Commit(message("Add a hook"))).await;
    assert_eq!(refused.unwrap_err().to_string(), "Run the formatter");

    let skipping = Commit {
        skip_hooks: true,
        ..message("Add a hook")
    };
    let state = folder.state_after(Request::Commit(skipping)).await;
    assert_eq!(state.last_commit.as_deref(), Some("Add a hook"));
}

/// Two copies of one repository, and the server between them.
fn two_copies() -> (Folder, Folder, Folder) {
    let server = Folder::empty();
    server.git(&["init", "--quiet", "--bare", "--initial-branch=main"]);
    let here = Folder::repository();
    let address = server.path().to_str().unwrap();
    here.git(&["remote", "add", "origin", address]);
    here.git(&["push", "--quiet", "--set-upstream", "origin", "main"]);
    let there = Folder::empty();
    there.git(&["clone", "--quiet", address, "."]);
    there.git(&["config", "user.name", "Alex"]);
    there.git(&["config", "user.email", "alex@example.com"]);
    (server, here, there)
}

#[tokio::test]
async fn commits_travel_through_the_server() {
    let (_server, here, there) = two_copies();
    here.write("here.txt", "here\n");
    here.commit("Add here");
    let state = here.state_after(Request::Read).await;
    assert_eq!((state.ahead, state.behind), (1, 0));
    assert!(state.can_undo);

    let state = here.state_after(Request::Push { force: false }).await;
    assert_eq!(state.ahead, 0);
    assert!(!state.can_undo);

    let state = there.state_after(Request::Fetch).await;
    assert_eq!(state.behind, 1);
    there.write("there.txt", "there\n");
    there.commit("Add there");
    let state = there.state_after(Request::Pull { rebase: true }).await;
    assert_eq!((state.ahead, state.behind), (1, 0));
    assert_eq!(there.read("here.txt"), "here\n");
}

#[tokio::test]
async fn a_pull_that_conflicts_changes_nothing() {
    let (_server, here, there) = two_copies();
    here.write("list.txt", "here\n");
    here.commit("Change here");
    here.git(&["push", "--quiet"]);
    there.write("list.txt", "there\n");
    there.commit("Change there");

    for rebase in [false, true] {
        let result = there.ask(Request::Pull { rebase }).await;

        assert!(matches!(result, Err(GitError::Conflict)));
        assert_eq!(there.read("list.txt"), "there\n");
        assert_eq!(there.git(&["status", "--porcelain"]), "");
    }
}

#[tokio::test]
async fn a_new_branch_is_pushed_and_found_on_the_other_side() {
    let (_server, here, there) = two_copies();
    here.state_after(Request::CreateBranch {
        name: "retry-webhooks".to_owned(),
    })
    .await;
    here.write("retry.txt", "retry\n");
    here.commit("Retry webhooks");
    let state = here.state_after(Request::Push { force: false }).await;
    assert_eq!(state.upstream.as_deref(), Some("origin/retry-webhooks"));

    there.state_after(Request::Fetch).await;
    let Reply::Branches(branches) = there.ask(Request::Branches).await.unwrap() else {
        panic!("not branches");
    };
    let mut names: Vec<_> = branches
        .iter()
        .map(|branch| (branch.name.as_str(), branch.is_remote, branch.is_current))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            ("main", false, true),
            ("origin/retry-webhooks", true, false)
        ]
    );

    let state = there
        .state_after(Request::Switch {
            branch: "origin/retry-webhooks".to_owned(),
        })
        .await;
    assert_eq!(state.branch.as_deref(), Some("retry-webhooks"));
}

#[tokio::test]
async fn names_that_look_like_options_are_refused() {
    let folder = Folder::repository();
    let requests = [
        Request::CreateBranch {
            name: "--orphan".to_owned(),
        },
        Request::Switch {
            branch: "--detach".to_owned(),
        },
        Request::ShowCommit {
            commit: "--output=stolen.txt".to_owned(),
        },
    ];

    for request in requests {
        folder.ask(request).await.unwrap_err();
    }

    assert_eq!(folder.git(&["status", "--porcelain"]), "");
    assert_eq!(folder.git(&["branch", "--show-current"]), "main");
}

#[tokio::test]
async fn the_history_comes_in_pages() {
    let folder = Folder::repository();
    folder.write("two.txt", "two\n");
    folder.commit("Add two");
    folder.git(&["tag", "v1"]);

    let page = |skip| Request::History {
        of: HistoryOf::AllBranches,
        skip,
        limit: 1,
    };
    let Reply::Commits { commits, has_more } = folder.ask(page(0)).await.unwrap() else {
        panic!("not a history");
    };
    assert!(has_more);
    assert_eq!(commits[0].title, "Add two");
    assert!(commits[0].is_own);
    assert_eq!(commits[0].refs, ["main", "v1"]);

    let Reply::Commits { commits, has_more } = folder.ask(page(1)).await.unwrap() else {
        panic!("not a history");
    };
    assert!(!has_more);
    assert_eq!(commits[0].title, "Add a list");
    assert!(commits[0].parents.is_empty());
}

#[tokio::test]
async fn a_walkthrough_of_uncommitted_work_has_new_files_too() {
    let folder = Folder::repository();
    folder.write("list.txt", &numbers(1..=21));
    folder.write("new.txt", "new\n");

    let request = Request::DiffAll(WalkthroughScope::Uncommitted);
    let Reply::Diffs(diffs) = folder.ask(request).await.unwrap() else {
        panic!("not diffs");
    };

    let names: Vec<_> = diffs.iter().map(|diff| diff.path.as_str()).collect();
    assert_eq!(names, ["list.txt", "new.txt"]);
    assert_eq!(changes(&diffs[1]), [(LineKind::Added, "new")]);
}

#[tokio::test]
async fn a_very_long_diff_is_cut() {
    let folder = Folder::repository();
    folder.write("long.txt", &numbers(1..=100_000));

    let diff = diff(&folder, "long.txt", Side::Unstaged).await;

    assert!(diff.is_cut);
    assert!(serde_json::to_string(&diff).unwrap().len() < 1_000_000);
}

/// `split-sender` is on `main`, and `retry-webhooks` on that.
fn stacked() -> Folder {
    let folder = Folder::repository();
    let branches = [("split-sender", "main"), ("retry-webhooks", "split-sender")];
    for (name, parent) in branches {
        folder.git(&["switch", "--quiet", "--create", name, parent]);
        let key = format!("git-town-branch.{name}.parent");
        folder.git(&["config", &key, parent]);
        folder.write(&format!("{name}.txt"), "one\n");
        folder.commit(name);
    }

    folder
}

async fn stack(folder: &Folder) -> Vec<StackBranch> {
    match folder.ask(Request::Stack).await.unwrap() {
        Reply::Stack(stack) => stack,
        other => panic!("not a stack: {other:?}"),
    }
}

#[tokio::test]
async fn a_stack_is_brought_up_to_date_from_below() {
    let folder = stacked();
    folder.git(&["switch", "--quiet", "main"]);
    folder.write("main.txt", "main\n");
    folder.commit("Move on");
    folder.git(&["switch", "--quiet", "split-sender"]);

    let before = stack(&folder).await;
    let names: Vec<_> = before.iter().map(|branch| branch.name.as_str()).collect();
    assert_eq!(names, ["retry-webhooks", "split-sender", "main"]);
    assert!(before[1].needs_sync && before[1].is_current);
    assert!(!before[0].needs_sync);

    let state = folder.state_after(Request::SyncStack).await;
    assert_eq!(state.branch.as_deref(), Some("split-sender"));
    assert!(stack(&folder).await.iter().all(|branch| !branch.needs_sync));
    let commits = folder.git(&["rev-list", "--count", "retry-webhooks"]);
    assert_eq!(commits, "4");
}

#[tokio::test]
async fn a_stack_that_conflicts_is_left_as_it_was() {
    let folder = stacked();
    folder.git(&["switch", "--quiet", "main"]);
    folder.write("split-sender.txt", "other\n");
    folder.commit("Take the name");
    folder.git(&["switch", "--quiet", "retry-webhooks"]);
    let before = folder.git(&["rev-parse", "split-sender", "retry-webhooks"]);

    let result = folder.ask(Request::SyncStack).await;

    assert!(matches!(result, Err(GitError::StackConflict(name)) if name == "split-sender"));
    let after = folder.git(&["rev-parse", "split-sender", "retry-webhooks"]);
    assert_eq!(before, after);
    assert_eq!(folder.git(&["branch", "--show-current"]), "retry-webhooks");
}

/// Stands for `gh`. It keeps what it was asked in `asked`, and the branch of each
/// pull request that it opened in `opened`.
const GH: &str = r#"
kept=$(dirname "$0")
echo "$@" >> "$kept/asked"
for option; do
    case $option in --head=*) head=${option#--head=} ;; esac
done
case $1-$2 in
pr-create)
    echo "$head" >> "$kept/opened"
    ;;
pr-list)
    if [ "$head" = split-sender ]; then
        echo '[{"number":40,"state":"MERGED","isDraft":false,"isCrossRepository":false},
               {"number":90,"state":"OPEN","isDraft":false,"isCrossRepository":true}]'
    elif grep -qx "$head" "$kept/opened" 2>/dev/null; then
        echo '[{"number":41,"state":"OPEN","isDraft":false,"isCrossRepository":false}]'
    else
        echo '[]'
    fi
    ;;
esac
"#;

/// A stack whose server is at `address`, and takes pushes in a folder.
fn with_forge(address: &str) -> (Folder, Folder) {
    let folder = stacked();
    let server = Folder::empty();
    server.git(&["init", "--quiet", "--bare"]);
    let path = server.path().to_string_lossy().into_owned();
    folder.git(&["remote", "add", "origin", address]);
    folder.git(&["config", "remote.origin.pushurl", &path]);
    (folder, server)
}

async fn pull_requests(folder: &Folder) -> Option<Vec<PullRequest>> {
    match folder.ask(Request::PullRequests).await.unwrap() {
        Reply::PullRequests(known) => known,
        other => panic!("not pull requests: {other:?}"),
    }
}

fn pull_request(branch: &str, number: u64, state: PullRequestState) -> PullRequest {
    PullRequest {
        branch: branch.to_owned(),
        number,
        state,
    }
}

fn propose(branch: &str) -> Request {
    Request::Propose {
        branch: branch.to_owned(),
    }
}

#[tokio::test]
async fn a_branch_is_pushed_and_proposed_onto_the_one_below_it() {
    let (folder, server) = with_forge("https://github.com/example/harbour.git");
    folder.program("gh", GH);
    let merged = pull_request("split-sender", 40, PullRequestState::Merged);
    assert_eq!(pull_requests(&folder).await, Some(vec![merged.clone()]));

    let early = folder.ask(propose("retry-webhooks")).await;
    assert!(matches!(early, Err(GitError::ParentNotPushed(name)) if name == "split-sender"));
    folder.git(&[
        "push",
        "--quiet",
        "--set-upstream",
        "origin",
        "split-sender",
    ]);
    folder.git(&["switch", "--quiet", "split-sender"]);
    folder.state_after(propose("retry-webhooks")).await;

    server.git(&["rev-parse", "--verify", "refs/heads/retry-webhooks"]);
    let asked = folder.read(".git/programs/asked");
    let create = "pr create --head=retry-webhooks --base=split-sender --title=retry-webhooks --body= \
         --repo=https://github.com/example/harbour";
    assert!(asked.lines().any(|line| line == create), "{asked}");
    let opened = pull_request("retry-webhooks", 41, PullRequestState::Open);
    let expected = Some(vec![merged, opened]);
    assert_eq!(pull_requests(&folder).await, expected);

    folder.state_after(propose("retry-webhooks")).await;
    let asked = folder.read(".git/programs/asked");
    let creates = asked.lines().filter(|line| *line == create);
    assert_eq!(creates.count(), 1, "it is not opened twice");
}

#[tokio::test]
async fn a_server_of_another_name_is_asked_what_it_is() {
    let (folder, _server) = with_forge("git@git.example.com:example/harbour.git");
    let script = r#"
case "$*" in
auth\ status*) echo git.example.com >&2 ;;
*--source-branch=retry-webhooks*)
    echo '[{"iid":7,"state":"opened","draft":true,"source_project_id":1,"target_project_id":1}]' ;;
*) echo '[]' ;;
esac
"#;
    folder.program("glab", script);

    let draft = pull_request("retry-webhooks", 7, PullRequestState::Draft);
    assert_eq!(pull_requests(&folder).await, Some(vec![draft]));
}

#[tokio::test]
async fn a_server_that_no_program_knows_has_no_pull_requests() {
    let (folder, _server) = with_forge("git@git.example.com:example/harbour.git");
    let unknown = "echo 'git.example.com has not been authenticated' >&2; exit 1";
    folder.program("glab", unknown);
    folder.program("gh", unknown);

    assert_eq!(pull_requests(&folder).await, None);
    let result = folder.ask(propose("split-sender")).await;
    assert!(matches!(result, Err(GitError::NoForge)));
}

#[tokio::test]
async fn a_problem_with_a_server_of_another_name_is_told() {
    let (folder, _server) = with_forge("git@git.example.com:example/harbour.git");
    let broken = r#"
case "$*" in
auth\ status*) echo git.example.com >&2 ;;
*) echo '500 Internal Server Error' >&2; exit 1 ;;
esac
"#;
    folder.program("glab", broken);
    folder.program("gh", "exit 127");
    let result = folder.ask(Request::PullRequests).await;
    assert!(matches!(result, Err(GitError::Refused(said)) if said.contains("500")));

    folder.program("glab", "echo 'no space left' >&2; exit 1");
    let result = folder.ask(Request::PullRequests).await;
    assert!(matches!(result, Err(GitError::Refused(said)) if said.contains("no space")));
}

#[tokio::test]
async fn only_the_repository_that_is_pushed_to_is_asked() {
    let (folder, _server) = with_forge("https://sam:pass@github.com/sam/harbour.git");
    let other = "https://github.com/example/harbour.git";
    folder.git(&["remote", "add", "upstream", other]);
    folder.git(&["push", "--quiet", "origin", "split-sender"]);
    folder.program("gh", GH);

    pull_requests(&folder).await;
    folder.state_after(propose("retry-webhooks")).await;

    let asked = folder.read(".git/programs/asked");
    let own = "--repo=https://github.com/sam/harbour";
    assert!(asked.lines().all(|line| line.ends_with(own)), "{asked}");
}

#[tokio::test]
async fn an_alias_of_ssh_stands_for_its_server() {
    let aliases = [
        "git@work:example/harbour.git",
        "ssh://git@work:443/example/harbour.git",
    ];
    for (address, name) in aliases.into_iter().zip(["github.com", "ssh.github.com"]) {
        let (folder, _server) = with_forge(address);
        folder.program("ssh", &format!("echo 'user git'\necho 'hostname {name}'"));
        folder.program("gh", GH);

        let merged = pull_request("split-sender", 40, PullRequestState::Merged);
        assert_eq!(pull_requests(&folder).await, Some(vec![merged]));
        let asked = folder.read(".git/programs/asked");
        let own = "--repo=https://github.com/example/harbour";
        assert!(asked.lines().all(|line| line.ends_with(own)), "{asked}");
    }
}

#[tokio::test]
async fn a_repository_cannot_vouch_for_its_own_server() {
    let (folder, _server) = with_forge("https://gitlab.example.com/example/harbour.git");
    let script = r#"
echo "$@" >> "$(dirname "$0")/asked"
case "$*" in
config*) echo gitlab.example.com ;;
*) echo 'gitlab.example.com has not been authenticated with glab' >&2; exit 1 ;;
esac
"#;
    folder.program("glab", script);

    let reply = folder.ask(Request::PullRequests).await.unwrap();

    let expected = Reply::OutOfReach {
        server: "gitlab.example.com".to_owned(),
        why: OutOfReach::NoLogin,
    };
    assert_eq!(reply, expected);
    let asked = folder.read(".git/programs/asked");
    assert!(!asked.contains("mr list"), "{asked}");
}

#[tokio::test]
async fn a_login_from_the_environment_counts_for_the_server_it_names() {
    let (folder, _server) = with_forge("git@git.example.com:example/harbour.git");
    let script = r#"
case "$*" in
auth*) echo 'no GitLab instances have been authenticated' >&2; exit 1 ;;
*) echo '[]' ;;
esac
"#;
    folder.program("glab", script);
    let prepare = folder.prepare();
    let prepare: Prepare = Arc::new(move |command| {
        let prepared = prepare(command);
        async move {
            let mut prepared = prepared.await?;
            let host = "https://git.example.com/".to_owned();
            prepared.environment.insert("GITLAB_HOST".to_owned(), host);
            Ok(prepared)
        }
        .boxed()
    });

    let git = Git::new(prepare, Arc::default());

    let reply = git.answer(Request::PullRequests).await.unwrap();
    assert_eq!(reply, Reply::PullRequests(Some(Vec::new())));
}

#[tokio::test]
async fn a_server_that_nobody_signed_in_to_gets_no_login() {
    let (folder, _server) = with_forge("https://github.example.com/example/harbour.git");
    let script = r#"
echo "$@" >> "$(dirname "$0")/asked"
echo 'You are not logged into any accounts on github.example.com' >&2
exit 1
"#;
    folder.program("gh", script);

    let reply = folder.ask(Request::PullRequests).await.unwrap();

    let expected = Reply::OutOfReach {
        server: "github.example.com".to_owned(),
        why: OutOfReach::NoLogin,
    };
    assert_eq!(reply, expected);
    let asked = folder.read(".git/programs/asked");
    assert_eq!(asked.trim(), "auth status --hostname=github.example.com");
}

#[tokio::test]
async fn an_open_pull_request_counts_more_than_a_newer_closed_one() {
    let (folder, _server) = with_forge("https://github.com/example/harbour.git");
    let script = r#"
case "$*" in
*--head=split-sender*)
    echo '[{"number":12,"state":"CLOSED","isDraft":false,"isCrossRepository":false},
           {"number":10,"state":"OPEN","isDraft":false,"isCrossRepository":false}]' ;;
*) echo '[]' ;;
esac
"#;
    folder.program("gh", script);
    let open = pull_request("split-sender", 10, PullRequestState::Open);
    assert_eq!(pull_requests(&folder).await, Some(vec![open]));
}

#[tokio::test]
async fn a_branch_that_follows_another_one_is_not_on_the_server() {
    let (folder, server) = with_forge("https://github.com/example/harbour.git");
    folder.program("gh", GH);
    folder.git(&["push", "--quiet", "origin", "main"]);
    folder.git(&["branch", "--set-upstream-to=origin/main", "split-sender"]);
    let result = folder.ask(propose("retry-webhooks")).await;
    assert!(matches!(result, Err(GitError::ParentNotPushed(name)) if name == "split-sender"));

    let fork = Folder::empty();
    fork.git(&["init", "--quiet", "--bare"]);
    let path = fork.path().to_string_lossy().into_owned();
    folder.git(&["remote", "add", "fork", &path]);
    let push = ["push", "--quiet", "--set-upstream", "fork"];
    folder.git(&[push.as_slice(), &["split-sender", "retry-webhooks"]].concat());
    folder.git(&["push", "--quiet", "origin", "split-sender"]);

    folder.state_after(propose("retry-webhooks")).await;

    server.git(&["rev-parse", "--verify", "refs/heads/retry-webhooks"]);
    let follows = folder.git(&["rev-parse", "--abbrev-ref", "retry-webhooks@{upstream}"]);
    assert_eq!(follows, "fork/retry-webhooks");
}

#[tokio::test]
async fn two_windows_open_one_pull_request() {
    let (folder, _server) = with_forge("https://github.com/example/harbour.git");
    folder.program("gh", GH);
    folder.git(&["push", "--quiet", "origin", "split-sender"]);
    let git = folder.shared_git();
    let branch = "retry-webhooks";
    let (first, second) = tokio::join!(git.answer(propose(branch)), git.answer(propose(branch)));
    first.unwrap();
    second.unwrap();
    let asked = folder.read(".git/programs/asked");
    let creates = asked.lines().filter(|line| line.starts_with("pr create"));
    assert_eq!(creates.count(), 1);
}

#[tokio::test]
async fn gitlab_gets_the_repository_twice_and_no_orders() {
    let (folder, _server) = with_forge("https://gitlab.com/example/harbour.git");
    folder.program(
        "glab",
        "echo \"$@\" >> \"$(dirname \"$0\")/asked\"\necho '[]'",
    );
    folder.git(&["switch", "--quiet", "split-sender"]);
    let message = "Split the sender\n\n/merge";
    folder.git(&["commit", "--quiet", "--amend", "--message", message]);

    folder.state_after(propose("split-sender")).await;

    let asked = folder.read(".git/programs/asked");
    let own = "https://gitlab.com/example/harbour";
    assert!(
        asked.contains(&format!("mr create --yes --head={own} ")),
        "{asked}"
    );
    assert!(
        asked.contains(&format!("--description=\\/merge --repo={own}")),
        "{asked}"
    );
}

#[tokio::test]
async fn a_policy_that_refuses_the_forge_is_named() {
    let (folder, _server) = with_forge("https://github.com/example/harbour.git");
    let refused = r#"echo 'Post "https://api.github.com/graphql": Forbidden' >&2; exit 1"#;
    folder.program("gh", refused);

    for request in [Request::PullRequests, propose("split-sender")] {
        let reply = folder.ask(request).await.unwrap();
        let expected = Reply::OutOfReach {
            server: "api.github.com".to_owned(),
            why: OutOfReach::Refused,
        };
        assert_eq!(reply, expected);
    }
}

#[tokio::test]
async fn a_missing_program_is_named() {
    let (folder, _server) = with_forge("https://github.com/example/harbour.git");
    folder.program("gh", "exit 127");

    let result = folder.ask(Request::PullRequests).await;

    assert!(matches!(result, Err(GitError::NoProgram("gh"))));
}

/// A copy of the server's repository that reaches it at git.example.com, through
/// the filter that a policy puts before it.
async fn behind_a_policy(speaks: Speaks) -> (Folder, Site) {
    let folder = Folder::repository();
    let site = Site::open(speaks).await;
    let (scheme, proxy) = (site.scheme(), site.address());
    folder.git(&["config", "http.proxy", &proxy]);
    let address = format!("{scheme}://git.example.com/harbour.git");
    folder.git(&["remote", "add", "origin", &address]);
    folder.git(&["config", "branch.main.remote", "origin"]);
    folder.git(&["config", "branch.main.merge", "refs/heads/main"]);
    (folder, site)
}

fn out_of_reach(why: OutOfReach) -> Reply {
    Reply::OutOfReach {
        server: "git.example.com".to_owned(),
        why,
    }
}

#[tokio::test]
async fn a_server_that_the_policy_refuses_is_named() {
    let (folder, _site) = behind_a_policy(Speaks::Refusal).await;
    let requests = [
        Request::Fetch,
        Request::Pull { rebase: false },
        Request::Push { force: false },
    ];

    for request in requests {
        let reply = folder.ask(request).await.unwrap();
        assert_eq!(reply, out_of_reach(OutOfReach::Refused));
    }
}

#[tokio::test]
async fn a_server_that_wants_a_login_is_named() {
    let (folder, _site) = behind_a_policy(Speaks::WantsLogin).await;

    let reply = folder.ask(Request::Fetch).await.unwrap();

    assert_eq!(reply, out_of_reach(OutOfReach::NoLogin));
}

#[tokio::test]
async fn fetching_goes_on_once_the_person_allows_it() {
    let server = Folder::repository();
    server.git(&["update-server-info"]);
    let (allow, allowed) = oneshot::channel();
    let files = server.path().join(".git");
    let (folder, mut site) = behind_a_policy(Speaks::FilesOnce { allowed, files }).await;
    folder.write("new.txt", "new\n");

    let git = folder.shared_git();
    let fetch = tokio::spawn({
        let git = git.clone();
        async move { git.answer(Request::Fetch).await }
    });
    site.asked().await;
    let staged = git.answer(Request::StageAll).await.unwrap();
    let Reply::State(State::Repository(staged)) = staged else {
        panic!("not the state of a repository: {staged:?}");
    };
    assert_eq!(staged.staged.len(), 1, "waiting stops nothing else");

    allow.send(()).unwrap();
    let fetched = fetch.await.unwrap().unwrap();
    assert!(matches!(fetched, Reply::State(_)), "{fetched:?}");
    folder.git(&["rev-parse", "--verify", "refs/remotes/origin/main"]);
}

#[tokio::test]
async fn a_commit_stays_when_it_cannot_be_pushed() {
    let (folder, _site) = behind_a_policy(Speaks::Refusal).await;
    folder.write("retry.txt", "retry\n");
    folder.ask(Request::StageAll).await.unwrap();

    let commit = Commit {
        push: true,
        ..message("Retry webhooks")
    };
    let reply = folder.ask(Request::Commit(commit)).await.unwrap();

    assert_eq!(reply, out_of_reach(OutOfReach::Refused));
    let state = folder.state_after(Request::Read).await;
    assert_eq!(state.last_commit.as_deref(), Some("Retry webhooks"));
}
