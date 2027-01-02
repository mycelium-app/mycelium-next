#![allow(clippy::unwrap_used)]

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

use runtime_server::copies::{Copies, CopyError, Restored};
use tempfile::TempDir;

const UNREADABLE_LIST: &str = "ignored files or attributes that cannot be read";

struct Machines {
    root: TempDir,
    folder: PathBuf,
    atlas: Copies,
    orion: Copies,
}

impl Machines {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("project");
        fs::create_dir(&folder).unwrap();
        Self {
            atlas: Copies::new(root.path().join("atlas/store"), root.path().join("atlas")),
            orion: Copies::new(root.path().join("orion/store"), root.path().join("orion")),
            root,
            folder,
        }
    }

    fn with_repository() -> Self {
        let machines = Self::new();
        machines.git(&["init", "-q", "-b", "feature"]);
        machines.write("changed", "one\r\n");
        machines.write("deleted", "gone");
        machines.write("renamed", "the same");
        machines.write("folder/inside", "deep");
        machines.commit();
        machines
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        let file = self.folder.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }

    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "work"]);
    }

    fn git(&self, arguments: &[&str]) -> String {
        git(&self.folder, arguments)
    }

    /// Sends the newest copy and returns how many bytes that took.
    fn send(&self) -> usize {
        let copy = self.atlas.newest().unwrap().unwrap();
        let held = self.orion.newest().unwrap();
        let mut sent = Vec::new();
        self.atlas.send(&copy, held.as_deref(), &mut sent).unwrap();
        self.orion.receive(&copy, &mut &sent[..]).unwrap();
        sent.len()
    }

    fn restore(&self, name: &str) -> Restored {
        self.orion.restore(&self.root.path().join(name)).unwrap()
    }

    fn refusal(&self) -> String {
        let refused = self.atlas.take(&self.folder, "entry 1");
        refused.unwrap_err().to_string()
    }

    fn move_folder(&self) -> Restored {
        self.atlas.take(&self.folder, "entry 1").unwrap();
        self.send();
        self.restore("moved")
    }
}

fn make_pipe(path: &Path) {
    let made = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(made.success());
}

fn git(folder: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "user.name=Sam", "-c", "user.email=sam@example.com"])
        .args(arguments)
        .current_dir(folder)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {arguments:?} failed");
    String::from_utf8(output.stdout).unwrap()
}

/// Every file with its mode and content, except Git's own.
fn files(folder: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
    let mut files = BTreeMap::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(next) = folders.pop() {
        for entry in fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            let about = fs::symlink_metadata(&path).unwrap();
            if path.ends_with(".git") {
                continue;
            }

            if about.is_dir() {
                folders.push(path);
                continue;
            }

            let content = if about.is_symlink() {
                fs::read_link(&path)
                    .unwrap()
                    .into_os_string()
                    .into_encoded_bytes()
            } else {
                fs::read(&path).unwrap()
            };
            let is_executable = about.permissions().mode() & 0o111;
            let name = path.strip_prefix(folder).unwrap().to_owned();
            files.insert(name, (is_executable, content));
        }
    }

    files
}

#[test]
fn a_repository_arrives_with_its_uncommitted_work_and_stays_untouched_itself() {
    let machines = Machines::with_repository();
    machines.write("changed", "two\r\n");
    machines.write("staged", "staged");
    machines.git(&["add", "staged"]);
    machines.write("new file", "new");
    machines.write("run", "#!/bin/sh");
    fs::set_permissions(
        machines.folder.join("run"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    fs::remove_file(machines.folder.join("deleted")).unwrap();
    fs::rename(
        machines.folder.join("renamed"),
        machines.folder.join("other"),
    )
    .unwrap();
    symlink("changed", machines.folder.join("link")).unwrap();
    let status = machines.git(&["status", "--porcelain"]);
    let references = machines.git(&["for-each-ref"]);
    let index = fs::read(machines.folder.join(".git/index")).unwrap();

    let moved = machines.move_folder().folder;

    assert_eq!(files(&moved), files(&machines.folder));
    for question in [&["rev-parse", "HEAD"][..], &["branch", "--show-current"]] {
        assert_eq!(git(&moved, question), machines.git(question));
    }

    let uncommitted = git(&moved, &["status", "--porcelain"]);
    assert!(uncommitted.contains(" M changed") && uncommitted.contains("?? staged"));
    assert_eq!(fs::read(machines.folder.join(".git/index")).unwrap(), index);
    assert_eq!(machines.git(&["status", "--porcelain"]), status);
    assert_eq!(machines.git(&["for-each-ref"]), references);
}

#[test]
fn a_folder_without_git_arrives_and_gets_nothing_added() {
    let machines = Machines::new();
    machines.write("notes/today", "text");
    machines.write(".gitignore", "secret\n");
    machines.write("secret", "placeholder");

    let restored = machines.move_folder();

    let mut expected = files(&machines.folder);
    expected.remove(Path::new("secret"));
    assert_eq!(files(&restored.folder), expected);
    assert_eq!(restored.description.ignored, ["secret"]);
    assert!(!machines.folder.join(".git").exists());
    assert!(!restored.folder.join(".git").exists());
}

#[test]
fn a_file_ignored_later_is_no_longer_copied() {
    let machines = Machines::new();
    machines.write("secret", "placeholder");
    machines.atlas.take(&machines.folder, "entry 1").unwrap();
    machines.write(".gitignore", "secret\n");

    let restored = machines.move_folder();

    assert!(!restored.folder.join("secret").exists());
}

/// A megabyte that cannot be compressed.
fn noise() -> Vec<u8> {
    let mut noise = 1_u32;
    let bytes = std::iter::repeat_with(|| {
        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (noise >> 24) as u8
    });
    bytes.take(1 << 20).collect()
}

#[test]
fn a_later_copy_sends_only_what_changed() {
    let machines = Machines::with_repository();
    machines.write("large", noise());
    machines.commit();
    machines.atlas.take(&machines.folder, "entry 1").unwrap();
    assert!(machines.send() > 1 << 20);

    machines.write("changed", "again");
    machines.commit();
    machines.write("changed", "and again");
    machines.atlas.take(&machines.folder, "entry 2").unwrap();
    assert!(machines.send() < 10_000);

    let restored = machines.restore("moved");
    assert_eq!(files(&restored.folder), files(&machines.folder));
    assert_eq!(restored.description.note, "entry 2");
}

#[test]
fn a_later_copy_leaves_out_what_was_never_committed_and_is_already_there() {
    for machines in [Machines::new(), Machines::with_repository()] {
        machines.write("folder/large", noise());
        machines.atlas.take(&machines.folder, "entry 1").unwrap();
        assert!(machines.send() > 1 << 20);

        machines.write("changed", "again");
        machines.atlas.take(&machines.folder, "entry 2").unwrap();
        assert!(machines.send() < 10_000);

        let restored = machines.restore("moved");
        assert_eq!(files(&restored.folder), files(&machines.folder));
        assert_eq!(restored.description.note, "entry 2");
    }
}

#[test]
fn a_copy_cut_off_on_the_way_leaves_the_one_before() {
    let machines = Machines::with_repository();
    machines.atlas.take(&machines.folder, "entry 1").unwrap();
    machines.send();
    let complete = machines.orion.newest().unwrap();
    machines.write("changed", "lost on the way");
    let copy = machines.atlas.take(&machines.folder, "entry 2").unwrap();
    let mut sent = Vec::new();
    let held = complete.as_deref();
    machines.atlas.send(&copy, held, &mut sent).unwrap();

    let half = &sent[..sent.len() / 2];
    machines.orion.receive(&copy, &mut &half[..]).unwrap_err();

    assert_eq!(machines.orion.newest().unwrap(), complete);
    assert_eq!(machines.restore("moved").description.note, "entry 1");
    machines.send();
    let restored = machines.restore("moved later");
    assert_eq!(files(&restored.folder), files(&machines.folder));
}

#[test]
fn a_file_above_the_limit_is_left_out_and_named() {
    let machines = Machines::with_repository();
    machines.write("changed", vec![b'a'; (50 << 20) + 1]);
    machines.write("video", vec![b'a'; (50 << 20) + 1]);

    let restored = machines.move_folder();

    assert_eq!(restored.description.too_large, ["changed", "video"]);
    assert_eq!(
        fs::read(restored.folder.join("changed")).unwrap(),
        b"one\r\n"
    );
    assert!(!restored.folder.join("video").exists());
}

/// Makes a repository in a folder of the chat, with one commit.
fn repository_in(machines: &Machines, name: &str) -> PathBuf {
    let folder = machines.folder.join(name);
    machines.write(&format!("{name}/committed"), name);
    git(&folder, &["init", "-q", "-b", "main"]);
    git(&folder, &["add", "-A"]);
    git(&folder, &["commit", "-q", "-m", "work"]);
    folder
}

#[test]
fn repositories_inside_the_folder_arrive_with_their_uncommitted_work() {
    for machines in [Machines::new(), Machines::with_repository()] {
        machines.write("notes", "three tablets");
        let first = repository_in(&machines, "first");
        let deep = repository_in(&machines, "first/deep/second");
        machines.write("first/committed", "changed since");
        machines.write("first/deep/second/new", "new");
        machines.write("first/.gitignore", "built/\n");
        machines.write("first/built/output", "large");

        let restored = machines.move_folder();

        let mut expected = files(&machines.folder);
        expected.remove(Path::new("first/built/output"));
        assert_eq!(files(&restored.folder), expected);
        assert_eq!(restored.description.ignored, ["first/built/"]);
        for (name, folder) in [("first", &first), ("first/deep/second", &deep)] {
            let moved = restored.folder.join(name);
            for question in [
                &["rev-parse", "HEAD"][..],
                &["branch", "--show-current"],
                &["status", "--porcelain"],
            ] {
                assert_eq!(git(&moved, question), git(folder, question), "{name}");
            }

            git(&moved, &["fsck", "--full"]);
        }
    }
}

#[test]
fn a_copy_follows_what_changes_in_a_repository_inside() {
    let machines = Machines::new();
    machines.write("project/one", "one");
    machines.atlas.take(&machines.folder, "entry 1").unwrap();
    machines.send();
    let project = repository_in(&machines, "project");
    machines.atlas.take(&machines.folder, "entry 2").unwrap();
    machines.send();
    machines.write("project/two", "two");
    git(&project, &["add", "-A"]);
    git(&project, &["commit", "-q", "-m", "more"]);

    let moved = machines.move_folder().folder;

    assert_eq!(files(&moved), files(&machines.folder));
    let newest = ["rev-parse", "HEAD"];
    assert_eq!(git(&moved.join("project"), &newest), git(&project, &newest));
}

#[test]
fn a_submodule_arrives_with_its_uncommitted_work() {
    let machines = Machines::with_repository();
    let library = Machines::with_repository();
    let from = library.folder.to_str().unwrap();
    let allowed = "protocol.file.allow=always";
    machines.git(&["-c", allowed, "submodule", "add", "-q", from, "library"]);
    machines.commit();
    machines.write("library/changed", "two");

    let moved = machines.move_folder().folder;

    assert_eq!(files(&moved), files(&machines.folder));
    let status = git(&moved.join("library"), &["status", "--porcelain"]);
    assert_eq!(status, " M changed\n");
    assert_eq!(git(&moved, &["status", "--porcelain"]), " M library\n");
}

#[test]
fn branches_that_were_not_pushed_and_stashes_arrive() {
    let machines = Machines::with_repository();
    let at = |name: &str| machines.git(&["rev-parse", name]);
    machines.git(&["update-ref", "refs/remotes/origin/pushed", "HEAD"]);
    machines.git(&["branch", "pushed"]);
    machines.git(&["switch", "-q", "-c", "other"]);
    machines.write("idea", "one");
    machines.commit();
    machines.git(&["switch", "-q", "feature"]);
    for stashed in ["first", "second"] {
        machines.write("changed", stashed);
        machines.git(&["stash", "push", "-q", "-m", stashed]);
    }

    let moved = machines.move_folder().folder;

    assert_eq!(git(&moved, &["rev-parse", "other"]), at("other"));
    let branches = git(&moved, &["branch", "--format=%(refname:short)"]);
    assert_eq!(branches, "feature\nother\n");
    let stashes = ["stash", "list", "--format=%H %gs"];
    assert_eq!(git(&moved, &stashes), machines.git(&stashes));
}

#[test]
fn a_copy_can_be_sent_after_the_next_one_could_not_be_taken() {
    let machines = Machines::with_repository();
    let project = repository_in(&machines, "project");
    let copy = machines.atlas.take(&machines.folder, "entry 1").unwrap();
    for unfinished in [project.join(".git"), machines.folder.join(".git")] {
        fs::write(unfinished.join("MERGE_HEAD"), "").unwrap();

        assert!(machines.atlas.take(&machines.folder, "entry 2").is_err());

        machines.atlas.send(&copy, None, &mut Vec::new()).unwrap();
    }
}

#[test]
fn an_empty_git_folder_is_not_a_repository() {
    let machines = Machines::new();
    fs::create_dir(machines.root.path().join(".git")).unwrap();
    machines.write("plain/notes", "three tablets");
    fs::create_dir(machines.folder.join("plain/.git")).unwrap();

    let moved = machines.move_folder().folder;

    assert_eq!(files(&moved), files(&machines.folder));
}

#[test]
fn a_repository_inside_that_cannot_be_copied_is_named() {
    let machines = Machines::new();
    let project = repository_in(&machines, "project");
    fs::write(project.join(".git/MERGE_HEAD"), "").unwrap();

    assert!(
        machines
            .refusal()
            .starts_with("the repository in project: a merge")
    );
}

#[test]
fn a_copy_cannot_put_a_repository_outside_itself() {
    let machines = Machines::with_repository();
    symlink("/tmp", machines.folder.join("link")).unwrap();
    repository_in(&machines, "project");
    let copy = machines.atlas.take(&machines.folder, "entry 1").unwrap();
    let store = machines.root.path().join("atlas/store");
    let message = git(&store, &["log", "-1", "--format=%B", &copy]);
    for outside in [
        "../..",
        "/tmp/x",
        "link",
        "link/inside",
        ".git",
        ".GIT/modules",
    ] {
        let changed = message.replace(r#""path":"project""#, &format!(r#""path":"{outside}""#));
        assert_ne!(changed, message);
        let tree = format!("{copy}^{{tree}}");
        let parents = [format!("{copy}^1"), format!("{copy}^2")];
        let forged = git(
            &store,
            &[
                "commit-tree",
                &tree,
                "-p",
                &parents[0],
                "-p",
                &parents[1],
                "-m",
                &changed,
            ],
        );
        git(&store, &["update-ref", "refs/runtime/copy", forged.trim()]);
        machines.send();
        let target = machines.root.path().join("moved");

        let refused = machines.orion.restore(&target);

        assert!(
            matches!(refused, Err(CopyError::OutsideFolder)),
            "{outside}"
        );
        assert!(!target.exists());
    }
}

#[test]
fn a_repository_in_the_middle_of_a_merge_waits() {
    let machines = Machines::with_repository();
    machines.git(&["checkout", "-q", "-b", "other"]);
    machines.write("changed", "theirs");
    machines.commit();
    machines.git(&["checkout", "-q", "feature"]);
    machines.write("deleted", "ours");
    machines.commit();
    machines.git(&["merge", "-q", "--no-commit", "other"]);

    let refused = machines.atlas.take(&machines.folder, "entry 1");
    assert!(matches!(refused, Err(CopyError::Unfinished)));

    machines.git(&["commit", "-q", "-m", "merged"]);
    machines.atlas.take(&machines.folder, "entry 1").unwrap();
}

#[test]
fn a_command_planted_in_the_repository_never_runs() {
    let machines = Machines::with_repository();
    let trace = machines.root.path().join("trace");
    let command = format!("touch {}; cat", trace.display());
    machines.git(&["config", "core.fsmonitor", &command]);
    machines.git(&["config", "core.sshCommand", &command]);
    machines.git(&["config", "core.pager", &command]);
    machines.write("changed", "two");
    let restored = machines.move_folder();
    assert_eq!(files(&restored.folder), files(&machines.folder));

    machines.git(&["config", "core.fsmonitor", "false"]);
    machines.write(".gitattributes", "* filter=planted\n");
    machines.git(&["config", "filter.planted.clean", &command]);
    assert!(machines.refusal().contains("Git filters"));
    machines.git(&["config", "--unset", "filter.planted.clean"]);

    let commit = machines.git(&["rev-parse", "HEAD"]);
    let object = format!(".git/objects/{}/{}", &commit[..2], commit[2..].trim());
    fs::remove_file(machines.folder.join(object)).unwrap();
    let address = "ssh://git@example.com/project.git";
    machines.git(&["config", "remote.origin.url", address]);
    assert!(machines.refusal().contains("git rev-parse failed"));
    machines.git(&["config", "remote.origin.promisor", "true"]);
    assert!(machines.refusal().contains("only part of their history"));

    assert!(!trace.exists());
}

#[test]
fn a_repository_git_cannot_read_is_not_taken_for_a_plain_folder() {
    let machines = Machines::with_repository();
    fs::remove_file(machines.folder.join(".git/HEAD")).unwrap();

    assert!(machines.refusal().contains("not a git repository"));
}

#[test]
fn files_outside_the_chats_repository_are_never_copied() {
    let machines = Machines::with_repository();
    let outside = machines.root.path().to_str().unwrap();
    machines.git(&["config", "core.worktree", outside]);

    assert!(machines.refusal().contains("away from their files"));
}

#[test]
fn a_file_ignored_by_the_repositorys_settings_is_not_copied() {
    let machines = Machines::with_repository();
    let list = machines.root.path().join("ignored");
    fs::write(&list, "secret\n").unwrap();
    machines.git(&["config", "core.excludesFile", list.to_str().unwrap()]);
    machines.write("secret", "placeholder");
    machines.write("changed", "two");

    let restored = machines.move_folder();

    assert_eq!(restored.description.ignored, ["secret"]);
    assert!(!restored.folder.join("secret").exists());
}

#[test]
fn a_file_ignored_outside_a_sparse_checkout_is_not_copied() {
    let machines = Machines::with_repository();
    machines.write("app/.gitignore", "secret\n");
    machines.write("app/text", "text");
    machines.commit();
    machines.git(&["sparse-checkout", "set", "--no-cone", "/changed"]);
    machines.write("app/secret", "placeholder");

    let restored = machines.move_folder();

    let names: Vec<PathBuf> = files(&restored.folder.join("app")).into_keys().collect();
    assert_eq!(names, [".gitignore", "text"].map(PathBuf::from));

    machines.git(&["sparse-checkout", "disable"]);
    machines.write("app/text", "seen again");
    machines.atlas.take(&machines.folder, "entry 2").unwrap();
    machines.send();
    let folder = machines.restore("moved again").folder;
    assert_eq!(fs::read(folder.join("app/text")).unwrap(), b"seen again");
}

#[test]
fn a_file_is_not_copied_if_the_list_that_ignores_it_is_only_staged() {
    let machines = Machines::with_repository();
    machines.write("app/.gitignore", "secret\n");
    machines.write("app/text", "only staged");
    machines.git(&["add", "app"]);
    machines.git(&["sparse-checkout", "set", "--no-cone", "/changed"]);
    machines.write("app/secret", "placeholder");

    let restored = machines.move_folder();

    let app = files(&restored.folder.join("app"));
    let names: Vec<&PathBuf> = app.keys().collect();
    assert_eq!(names, [Path::new(".gitignore"), Path::new("text")]);
    assert_eq!(app[Path::new("text")].1, b"only staged");
}

#[test]
fn an_ignore_list_without_an_end_is_not_read() {
    let machines = Machines::with_repository();
    machines.git(&["config", "core.excludesFile", "/dev/zero"]);
    machines.atlas.take(&machines.folder, "entry 1").unwrap();

    let pipe = machines.root.path().join("pipe");
    make_pipe(&pipe);
    machines.git(&["config", "core.excludesFile", pipe.to_str().unwrap()]);
    assert!(machines.refusal().contains(UNREADABLE_LIST));

    machines.git(&["config", "filter.unused.clean", "cat"]);
    assert!(machines.refusal().contains(UNREADABLE_LIST));
    machines.git(&["config", "--unset", "core.excludesFile"]);
    machines.git(&["config", "core.attributesFile", pipe.to_str().unwrap()]);
    assert!(machines.refusal().contains(UNREADABLE_LIST));
}

#[test]
fn a_pipe_in_place_of_one_of_gits_lists_is_refused_at_once() {
    for name in [
        "folder/.gitignore",
        "folder/.gitattributes",
        ".git/info/attributes",
    ] {
        let machines = Machines::with_repository();
        make_pipe(&machines.folder.join(name));
        assert!(machines.refusal().contains(UNREADABLE_LIST), "{name}");
    }
}

#[test]
fn a_file_replaced_by_a_pipe_is_left_out_and_named() {
    let machines = Machines::with_repository();
    fs::remove_file(machines.folder.join("changed")).unwrap();
    make_pipe(&machines.folder.join("changed"));

    let restored = machines.move_folder();

    assert_eq!(restored.description.unreadable, ["changed"]);
}

#[test]
fn a_repository_with_a_damaged_branch_is_refused() {
    let machines = Machines::with_repository();
    fs::write(machines.folder.join(".git/refs/heads/feature"), "").unwrap();

    machines.refusal();
}

#[test]
fn a_repository_with_a_damaged_list_of_branches_is_refused() {
    for damaged in ["", "not a branch\n"] {
        let machines = Machines::with_repository();
        machines.git(&["pack-refs", "--all"]);
        fs::write(machines.folder.join(".git/packed-refs"), damaged).unwrap();

        machines.refusal();
    }
}

#[test]
fn a_repository_without_a_commit_arrives() {
    let machines = Machines::new();
    machines.git(&["init", "-q", "-b", "feature"]);
    machines.write("text", "text");

    let restored = machines.move_folder();

    assert_eq!(files(&restored.folder), files(&machines.folder));
    let branch = git(&restored.folder, &["branch", "--show-current"]);
    assert_eq!(branch, "feature\n");
}

#[test]
fn a_folder_that_is_already_there_is_left_alone() {
    let machines = Machines::with_repository();
    machines.atlas.take(&machines.folder, "entry 1").unwrap();
    machines.send();
    let target = machines.root.path().join("target");
    fs::create_dir(&target).unwrap();

    let refused = machines.orion.restore(&target);

    assert!(matches!(refused, Err(CopyError::AlreadyThere)));
    assert!(target.exists());
}

#[test]
fn a_file_no_longer_tracked_and_now_ignored_is_not_copied() {
    let machines = Machines::with_repository();
    machines.write("secret", "old");
    machines.commit();
    machines.git(&["rm", "-q", "--cached", "secret"]);
    machines.write(".gitignore", "secret\n");
    machines.write("secret", "new");

    assert!(!machines.move_folder().folder.join("secret").exists());
}

#[test]
fn files_git_was_told_to_overlook_arrive_as_committed() {
    let machines = Machines::with_repository();
    machines.git(&["update-index", "--skip-worktree", "changed", "deleted"]);
    machines.write("changed", "a local secret");
    fs::remove_file(machines.folder.join("deleted")).unwrap();

    let restored = machines.move_folder();

    let content = |name| fs::read(restored.folder.join(name)).unwrap();
    assert_eq!(content("changed"), b"one\r\n");
    assert_eq!(content("deleted"), b"gone");
    assert_eq!(restored.description.ignored, ["changed"]);
}

#[test]
fn a_file_that_cannot_be_read_is_left_out_and_named() {
    let machines = Machines::with_repository();
    machines.write("closed", "text");
    let closed = machines.folder.join("closed");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    machines.write("changed", "two");

    let restored = machines.move_folder();

    assert_eq!(restored.description.unreadable, ["closed"]);
    assert_eq!(fs::read(restored.folder.join("changed")).unwrap(), b"two");
}

#[test]
fn an_overlooked_file_in_a_closed_folder_is_named() {
    let machines = Machines::with_repository();
    machines.git(&["update-index", "--assume-unchanged", "folder/inside"]);
    let closed = machines.folder.join("folder");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();

    let restored = machines.move_folder();

    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(restored.description.unreadable, ["folder/inside"]);
}

#[test]
fn a_folder_replaced_by_a_link_arrives_as_a_link() {
    let machines = Machines::with_repository();
    let folder = machines.folder.join("folder");
    fs::rename(&folder, machines.folder.join("elsewhere")).unwrap();
    symlink("elsewhere", &folder).unwrap();
    machines.write("elsewhere/inside", "changed since");

    let restored = machines.move_folder();

    assert_eq!(files(&restored.folder), files(&machines.folder));
}

#[test]
fn a_file_that_grew_too_large_is_gone_from_a_plain_folder() {
    let machines = Machines::new();
    machines.write("video", "short");
    machines.atlas.take(&machines.folder, "entry 1").unwrap();
    machines.write("video", vec![b'a'; (50 << 20) + 1]);

    let restored = machines.move_folder();

    assert_eq!(restored.description.too_large, ["video"]);
    assert!(!restored.folder.join("video").exists());
}

#[test]
fn copying_goes_on_after_git_was_killed() {
    let machines = Machines::with_repository();
    machines.atlas.take(&machines.folder, "entry 1").unwrap();
    let lock = machines.root.path().join("atlas/store/index.lock");
    fs::write(lock, "").unwrap();
    machines.write("changed", "two");

    machines.atlas.take(&machines.folder, "entry 2").unwrap();
}

#[test]
fn runtimes_own_files_are_not_part_of_a_copy() {
    let machines = Machines::new();
    machines.write("text", "text");
    let data = machines.folder.join("a [data] folder");
    fs::create_dir_all(data.join("chats")).unwrap();
    fs::write(data.join("chats/log"), "another chat").unwrap();
    machines.write(".gitignore", "*\n!*/\n!text\n!log\n!.gitignore\n");
    let copies = Copies::new(data.join("store"), &data);

    let first = copies.take(&machines.folder, "entry 1").unwrap();
    let second = copies.take(&machines.folder, "entry 1").unwrap();

    assert_eq!(first, second);
    let restored = copies.restore(&machines.root.path().join("moved"));
    let names: Vec<PathBuf> = files(&restored.unwrap().folder).into_keys().collect();
    assert_eq!(names, [".gitignore", "text"].map(PathBuf::from));
}

#[test]
fn a_throwaway_folder_is_not_part_of_a_repository_around_it() {
    let machines = Machines::with_repository();
    let data = machines.folder.join("data");
    let throwaway = data.join("folders/chat");
    fs::create_dir_all(&throwaway).unwrap();
    fs::write(throwaway.join("text"), "text").unwrap();
    let copies = Copies::new(data.join("store"), &data);

    copies.take(&throwaway, "entry 1").unwrap();

    let restored = copies.restore(&machines.root.path().join("moved"));
    let restored = restored.unwrap();
    assert_eq!(restored.description.repository, None);
    assert_eq!(files(&restored.folder), files(&throwaway));
}

#[test]
fn a_chat_in_an_ignored_folder_is_refused() {
    let machines = Machines::with_repository();
    machines.write(".gitignore", "out/\n");
    machines.write("out/chat/text", "text");

    let refused = machines
        .atlas
        .take(&machines.folder.join("out/chat"), "entry 1");

    assert!(refused.unwrap_err().to_string().contains("ignore list"));
}

#[test]
fn a_checked_out_commit_arrives_without_a_branch() {
    let machines = Machines::with_repository();
    machines.git(&["checkout", "-q", "--detach"]);

    let moved = machines.move_folder().folder;

    assert_eq!(git(&moved, &["branch", "--show-current"]), "");
    assert_eq!(
        git(&moved, &["rev-parse", "HEAD"]),
        machines.git(&["rev-parse", "HEAD"])
    );
}

#[test]
fn a_branch_keeps_its_name_beside_a_tag_of_the_same_name() {
    let machines = Machines::with_repository();
    machines.git(&["tag", "feature"]);

    let moved = machines.move_folder().folder;

    assert_eq!(git(&moved, &["branch", "--show-current"]), "feature\n");
}

#[test]
fn a_copy_with_something_missing_is_not_taken_for_complete() {
    let machines = Machines::with_repository();
    let copy = machines.atlas.take(&machines.folder, "entry 1").unwrap();
    let store = machines.root.path().join("atlas/store");
    let list = machines.root.path().join("list");
    fs::write(&list, &copy).unwrap();
    let only_commit = Command::new("git")
        .args(["pack-objects", "--stdout", "-q"])
        .env("GIT_DIR", store)
        .stdin(fs::File::open(list).unwrap())
        .output()
        .unwrap();
    assert!(only_commit.status.success());

    let received = machines.orion.receive(&copy, &mut &only_commit.stdout[..]);

    received.unwrap_err();
    assert_eq!(machines.orion.newest().unwrap(), None);
}

#[test]
fn a_damaged_copy_is_replaced_by_a_whole_one() {
    let machines = Machines::with_repository();
    let moved = machines.move_folder().folder;
    fs::remove_dir_all(&machines.folder).unwrap();
    let borrowed = "atlas/store/objects/info/alternates";
    fs::write(machines.root.path().join(borrowed), "").unwrap();
    fs::write(moved.join("changed"), "on orion").unwrap();
    let copy = machines.orion.take(&moved, "entry 2").unwrap();
    let send = || {
        let held = machines.atlas.newest().unwrap();
        let mut sent = Vec::new();
        let held = held.as_deref();
        machines.orion.send(&copy, held, &mut sent).unwrap();
        machines.atlas.receive(&copy, &mut &sent[..])
    };

    send().unwrap_err();
    send().unwrap();

    let back = machines.root.path().join("back");
    let back = machines.atlas.restore(&back).unwrap().folder;
    assert_eq!(files(&back), files(&moved));
}

#[test]
fn an_id_that_is_a_git_option_is_refused() {
    let machines = Machines::with_repository();
    let copy = machines.atlas.take(&machines.folder, "entry 1").unwrap();
    let option = "--output=planted";

    let sent = machines.atlas.send(&copy, Some(option), &mut Vec::new());
    let received = machines.orion.receive(option, &mut &[][..]);

    assert!(matches!(sent, Err(CopyError::Malformed)));
    assert!(matches!(received, Err(CopyError::Malformed)));
}

#[test]
fn a_copy_cannot_name_a_folder_outside_itself() {
    let machines = Machines::with_repository();
    symlink("/tmp", machines.folder.join("link")).unwrap();
    let copy = machines.atlas.take(&machines.folder, "entry 1").unwrap();
    let store = machines.root.path().join("atlas/store");
    let message = git(&store, &["log", "-1", "--format=%B", &copy]);
    for outside in ["../..", "/tmp", "link", "link/inside"] {
        let changed = message.replace(r#""subfolder":"""#, &format!(r#""subfolder":"{outside}""#));
        assert_ne!(changed, message);
        let tree = format!("{copy}^{{tree}}");
        let parent = format!("{copy}^");
        let forged = git(
            &store,
            &["commit-tree", &tree, "-p", &parent, "-m", &changed],
        );
        git(&store, &["update-ref", "refs/runtime/copy", forged.trim()]);
        machines.send();
        assert_eq!(
            machines.orion.newest().unwrap().as_deref(),
            Some(forged.trim())
        );
        let target = machines.root.path().join("moved");

        let refused = machines.orion.restore(&target);

        assert!(matches!(refused, Err(CopyError::OutsideFolder)));
        assert!(!target.exists());
    }
}

#[test]
fn a_remote_arrives_without_its_login() {
    let machines = Machines::with_repository();
    let web = "https://sam:placeholder@example.com/project.git";
    machines.git(&["remote", "add", "origin", web]);
    let ssh = "ssh://git@example.com:2222/project.git";
    machines.git(&["remote", "add", "backup", ssh]);
    let second = "https://example.org/project.git";
    machines.git(&["remote", "set-url", "--add", "origin", second]);

    let moved = machines.move_folder().folder;

    let address = |name| git(&moved, &["remote", "get-url", name]);
    assert_eq!(address("origin").trim(), "https://example.com/project.git");
    assert_eq!(address("backup").trim(), ssh);
    let all = git(&moved, &["remote", "get-url", "--all", "origin"]);
    assert_eq!(all, format!("https://example.com/project.git\n{second}\n"));
}

#[test]
fn two_chats_in_one_folder_and_a_subfolder_keep_their_own_copies() {
    let machines = Machines::with_repository();
    let data = machines.root.path().join("willow");
    let willow = Copies::new(data.join("store"), data);
    let first = machines.atlas.take(&machines.folder, "entry 1").unwrap();
    machines.write("changed", "two");
    let subfolder = machines.folder.join("folder");
    let second = willow.take(&subfolder, "entry 9").unwrap();

    assert_eq!(machines.atlas.newest().unwrap(), Some(first));
    assert_eq!(willow.newest().unwrap().as_ref(), Some(&second));
    let mut sent = Vec::new();
    willow.send(&second, None, &mut sent).unwrap();
    machines.orion.receive(&second, &mut &sent[..]).unwrap();
    let restored = machines.restore("moved");
    assert_eq!(fs::read(restored.folder.join("inside")).unwrap(), b"deep");
}

#[test]
fn a_moved_chat_can_move_back() {
    let machines = Machines::with_repository();
    let moved = machines.move_folder().folder;
    fs::write(moved.join("changed"), "on orion").unwrap();
    let copy = machines.orion.take(&moved, "entry 2").unwrap();
    let held = machines.atlas.newest_whole().unwrap();
    let mut sent = Vec::new();
    machines
        .orion
        .send(&copy, held.as_deref(), &mut sent)
        .unwrap();
    machines.atlas.receive(&copy, &mut &sent[..]).unwrap();

    let back = machines.root.path().join("back");
    let back = machines.atlas.restore(&back).unwrap().folder;

    assert_eq!(files(&back), files(&moved));
}

#[test]
fn a_copy_that_needs_the_repository_is_kept_until_a_whole_one_arrives() {
    let machines = Machines::with_repository();
    machines.write("changed", "not committed");
    let expected = files(&machines.folder);
    let atlas = &machines.atlas;
    let copy = atlas.take(&machines.folder, "entry 1").unwrap();
    let sent_by_a_machine_that_has = |held: Option<&str>| {
        let mut sent = Vec::new();
        atlas.send(&copy, held, &mut sent).unwrap();
        sent
    };
    let nothing = sent_by_a_machine_that_has(Some(&copy));
    let whole = sent_by_a_machine_that_has(None);
    assert_eq!(atlas.newest_whole().unwrap(), None);

    atlas.receive(&copy, &mut &nothing[..]).unwrap_err();

    assert!(atlas.borrows().unwrap());
    assert_eq!(atlas.newest().unwrap().as_ref(), Some(&copy));

    atlas.receive(&copy, &mut &whole[..]).unwrap();

    assert!(!atlas.borrows().unwrap());
    assert_eq!(atlas.newest_whole().unwrap().as_ref(), Some(&copy));
    fs::remove_dir_all(&machines.folder).unwrap();
    let restored = atlas.restore(&machines.folder).unwrap();
    assert_eq!(files(&restored.folder), expected);
}
