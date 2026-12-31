use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::{OsStr, OsString},
    fs,
    fs::File,
    io::{self, Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::FileTypeExt,
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{OnceLock, mpsc},
    thread,
    time::Duration,
};

use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::files::find_on_path;

/// Within a home folder.
pub const SETTINGS_FOLDER: &str = ".config";
const FILTERS: &str = r"^filter\..*\.(clean|smudge|process)$";
/// Where Git usually is on a machine whose `PATH` does not have it.
const USUAL_GIT: &str = "/usr/bin/git";
const COPY: &str = "refs/runtime/copy";
/// Names the folders whose objects a store uses without having them.
const BORROWED: &str = "objects/info/alternates";
/// Where that list is while a store is used without it.
const SET_ASIDE: &str = "objects/info/alternates-set-aside";
/// Holds the path of the folder that was copied last.
const TAKEN_FROM: &str = "taken-from";
const LARGEST_FILE: u64 = 50 << 20;
const LARGEST_FOLDER: u64 = 1 << 30;
const LARGEST_IGNORE_LIST: u64 = 1 << 20;
const UNREADABLE_LIST: &str = "a list of ignored files or attributes that cannot be read";
const NAMED_AT_MOST: usize = 100;
const LONGEST_COMMAND: Duration = Duration::from_secs(600);
/// What a Git program that was killed leaves behind.
const LOCKS: [&str; 6] = [
    "config.lock",
    "HEAD.lock",
    "index.lock",
    "restored-index.lock",
    "packed-refs.lock",
    "refs/runtime/copy.lock",
];
/// The last file that a new store gets.
const ATTRIBUTES_OF_STORE: &str = "info/attributes";
/// Files are copied byte for byte, whatever the repository asks Git to convert.
const NO_CONVERSION: &str = "* -text -filter -ident -working-tree-encoding\n";
const UNFINISHED: [&str; 6] = [
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "rebase-merge",
    "rebase-apply",
];

#[derive(Debug, Error)]
pub enum CopyError {
    #[error("a merge, rebase or similar step in this repository is not finished")]
    Unfinished,
    #[error("folders with {0} are not copied yet")]
    NotCovered(&'static str),
    #[error("the folder's files are larger than {} MiB together", LARGEST_FOLDER >> 20)]
    TooLarge,
    #[error("the folder is already there")]
    AlreadyThere,
    #[error("git was not found. Install it on this machine, then start Mycelium Runtime again")]
    GitMissing,
    #[error("there is no copy of this folder")]
    NoCopy,
    #[error("the other machine sent something that is not a commit or an address")]
    Malformed,
    #[error("the copy names a folder outside itself")]
    OutsideFolder,
    #[error("git {command} failed: {message}")]
    Git { command: String, message: String },
    #[error("the copy's description could not be read")]
    Description(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

type Result<T> = std::result::Result<T, CopyError>;

/// What a copy says about the folder it was made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Description {
    /// What the caller wants to find again, such as the last log entry the copy
    /// belongs to.
    pub note: String,
    /// `None` for a folder without Git.
    pub repository: Option<Repository>,
    /// The chat's folder within what was copied. Empty if it is the same.
    pub subfolder: PathBuf,
    /// Files that Git ignores or was told to overlook, at most a hundred.
    pub ignored: Vec<String>,
    /// Files above the size limit. A copy has the committed version of those
    /// that have one, and of the unreadable ones.
    pub too_large: Vec<String>,
    pub unreadable: Vec<String>,
    /// What else is missing, in Git's own words.
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    /// `None` if there is no commit yet.
    pub commit: Option<String>,
    /// `None` if a commit is checked out instead of a branch.
    pub branch: Option<String>,
    /// Names and addresses, without any login in them.
    pub remotes: Vec<(String, String)>,
}

/// Where a restored folder is, and what it lacks.
#[derive(Debug)]
pub struct Restored {
    pub folder: PathBuf,
    pub description: Description,
}

/// The copies of one chat's folder, as Git data of Runtime's own. The folder's
/// own Git data is only read, and no command that it configures is run.
#[derive(Clone)]
pub struct Copies {
    store: PathBuf,
    data_folder: PathBuf,
}

/// Where the files are, and the Git data they belong to.
struct Source {
    top: PathBuf,
    subfolder: PathBuf,
    git: Option<GitData>,
}

struct GitData {
    top: PathBuf,
    own: PathBuf,
    shared: PathBuf,
}

/// What the repository's own staging area says.
#[derive(Default)]
struct Tracked {
    files: BTreeSet<Vec<u8>>,
    /// Files Git was told to overlook, such as those outside a sparse checkout,
    /// with the mode, object and stage that Git has for them.
    overlooked: BTreeMap<Vec<u8>, Vec<u8>>,
}

/// Has a store use only its own objects while it lives.
struct SetAside {
    borrowed: PathBuf,
    aside: PathBuf,
}

impl SetAside {
    fn new(store: &Path) -> Result<Self> {
        let set_aside = Self {
            borrowed: store.join(BORROWED),
            aside: store.join(SET_ASIDE),
        };
        rename_if_there(&set_aside.borrowed, &set_aside.aside)?;
        Ok(set_aside)
    }

    /// Ends the borrowing for good.
    fn forget(self) -> Result<()> {
        match fs::remove_file(&self.aside) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

impl Drop for SetAside {
    fn drop(&mut self) {
        let _ = rename_if_there(&self.aside, &self.borrowed);
    }
}

impl Copies {
    /// `store` is where the copies are kept. Nothing below `data_folder`, where
    /// Runtime keeps its own files, is copied as part of a folder around it.
    pub fn new(store: impl Into<PathBuf>, data_folder: impl Into<PathBuf>) -> Self {
        Self {
            store: store.into(),
            data_folder: data_folder.into(),
        }
    }

    /// Copies the folder as it is now and returns the copy's ID. The same
    /// folder and note give the same ID.
    pub fn take(&self, folder: &Path, note: &str) -> Result<String> {
        let _in_use = self.open()?;
        fs::write(self.store.join(TAKEN_FROM), folder.as_os_str().as_bytes())?;
        let data_folder = canonical(&self.data_folder)?;
        let source = Source::find(folder, &data_folder)?;
        refuse_pipes(&source.top)?;
        let ignored_everywhere = source.lists_for_every_folder()?;
        let repository = source.git.as_ref().map(GitData::describe).transpose()?;
        let tracked = source.git.as_ref().map(GitData::tracked).transpose()?;
        let tracked = tracked.unwrap_or_default();
        self.borrow_from(&source, &data_folder, ignored_everywhere)?;

        let commit = repository.as_ref().and_then(|it| it.commit.as_deref());
        if let Some(commit) = commit {
            self.within(&source, &["read-tree", "--reset", commit])?;
        }

        self.overlook(&source, &tracked)?;

        let listing = ["ls-files", "-ci", "--exclude-standard", "-z"];
        let mut ignored_since = self.within(&source, &listing)?;
        ignored_since = split(&ignored_since)
            .filter(|file| !tracked.files.contains(*file))
            .flat_map(|file| [file, b"\0"].concat())
            .collect();
        self.remove(&source, &ignored_since)?;

        let mut description = Description {
            note: note.to_owned(),
            subfolder: source.subfolder.clone(),
            ignored: Vec::new(),
            too_large: Vec::new(),
            unreadable: Vec::new(),
            warnings: Vec::new(),
            repository: repository.clone(),
        };
        self.add_changes(&source, &data_folder, &tracked, &mut description)?;
        let staged = self.within(&source, &["ls-files", "-s", "-z"])?;
        if split(&staged).any(|line| line.starts_with(b"160000 ")) {
            return Err(CopyError::NotCovered("submodules"));
        }

        let listing = ["ls-files", "-oi", "--exclude-standard", "--directory", "-z"];
        let ignored = self.within(&source, &listing)?;
        let is_around_chat = |ignored: &[u8]| source.subfolder.starts_with(path(ignored));
        if split(&ignored).any(is_around_chat) {
            return Err(CopyError::NotCovered("their place on Git's ignore list"));
        }

        let ignored = split(&ignored).filter(|file| !source.is_runtimes(file, &data_folder));
        description.ignored.extend(ignored.map(name));
        description.ignored.truncate(NAMED_AT_MOST);
        let tree = text(self.within(&source, &["write-tree"])?);
        let mut arguments = vec!["commit-tree", &tree];
        if let Some(commit) = commit {
            arguments.extend(["-p", commit]);
        }

        let message = serde_json::to_vec(&description)?;
        let copy = text(run(self.git().args(arguments), &message)?);
        self.keep(&copy)?;
        Ok(copy)
    }

    pub fn store(&self) -> &Path {
        &self.store
    }

    /// Deletes every copy, once nothing else changes them.
    pub fn delete(&self) -> Result<()> {
        if !self.store.exists() {
            return Ok(());
        }

        let in_use = File::create(self.store.join("runtime.lock"))?;
        in_use.lock()?;
        fs::remove_dir_all(&self.store)?;
        Ok(())
    }

    /// Puts the copies in `fresh` in the place of these, once nothing else changes them.
    pub fn replace_with(&self, fresh: &Self) -> Result<()> {
        self.delete()?;
        fs::rename(&fresh.store, &self.store)?;
        Ok(())
    }

    /// Whether the newest copy lacks something or something in it cannot be read. It reads
    /// all of it.
    pub fn is_damaged(&self) -> Result<bool> {
        let Some(newest) = self.newest()? else {
            return Ok(true);
        };
        let arguments = ["fsck", "--full", "--no-dangling", "--no-progress", &newest];
        Ok(run(self.git().args(arguments), &[]).is_err())
    }

    /// The newest complete copy.
    pub fn newest(&self) -> Result<Option<String>> {
        if !self.store.join(ATTRIBUTES_OF_STORE).exists() {
            return Ok(None);
        }

        let format = "--format=%(objectname)";
        let copy = text(run(self.git().args(["for-each-ref", format, COPY]), &[])?);
        Ok(Some(copy).filter(|copy| !copy.is_empty()))
    }

    pub fn newest_described(&self) -> Result<Option<(String, Description)>> {
        let Some(copy) = self.newest()? else {
            return Ok(None);
        };
        let description = self.description(&copy)?;
        Ok(Some((copy, description)))
    }

    /// The newest copy, unless it needs objects that only the folder's repository
    /// has.
    pub fn newest_whole(&self) -> Result<Option<String>> {
        if !self.borrows()? {
            return self.newest();
        }

        let _in_use = self.open()?;
        let _aside = SetAside::new(&self.store)?;
        let newest = self.newest()?;
        Ok(newest.filter(|newest| self.is_complete(newest)))
    }

    /// The folder on this machine that was copied last. `None` if none was, or only
    /// by an earlier version.
    pub fn taken_from(&self) -> Result<Option<PathBuf>> {
        let folder = read_if_there(&self.store.join(TAKEN_FROM))?;
        Ok((!folder.is_empty()).then(|| OsString::from_vec(folder).into()))
    }

    /// Whether the copies can need objects that only the folder's repository has. An
    /// agent can have that repository name others, which Git then reads too.
    pub fn borrows(&self) -> Result<bool> {
        let lists = [SET_ASIDE, BORROWED, SET_ASIDE].map(|list| self.store.join(list));
        for list in lists {
            if !read_if_there(&list)?.is_empty() {
                return Ok(true);
            }
        }

        Ok(false)
    }

    /// Writes what a machine that has the copy `held` lacks of `copy`. It reads
    /// whatever the folder's repository names, so for a chat with a policy it
    /// belongs in a sandbox while the store [`borrows`](Self::borrows).
    pub fn send(&self, copy: &str, held: Option<&str>, to: &mut impl Write) -> Result<()> {
        [Some(copy), held]
            .into_iter()
            .flatten()
            .try_for_each(check_id)?;
        let mut wanted = format!("{copy}\n");
        if let Some(held) = held.filter(|held| self.has(held, copy)) {
            wanted.push_str(&format!("^{held}\n^{held}^{{tree}}\n"));
        }

        let arguments = ["pack-objects", "--revs", "--thin", "--stdout", "-q"];
        let mut command = self.git();
        stream(command.args(arguments), None, &mut wanted.as_bytes(), to).map(drop)
    }

    /// Stores what [`Copies::send`] wrote, which must leave out at most what
    /// [`Copies::newest_whole`] has. The store borrows nothing afterwards. The copy
    /// before it stays the newest one unless this one arrived in full. If that copy
    /// turns out to be damaged it is forgotten, so that the next one is sent whole.
    /// One that needs the folder's repository is kept.
    ///
    /// `from` has to end or fail by itself when the sender goes quiet.
    pub fn receive(&self, copy: &str, from: &mut (impl Read + Send)) -> Result<()> {
        check_id(copy)?;
        let _in_use = self.open()?;
        let borrowed = self.borrows()?;
        let aside = SetAside::new(&self.store)?;
        let held = self.newest()?;
        let held = held.filter(|held| !borrowed || self.is_complete(held));
        let received = self.store_received(copy, held.is_some(), from);
        if received.is_ok() {
            return aside.forget();
        }

        if !borrowed && held.is_some_and(|held| !self.is_complete(&held)) {
            run(self.git().args(["update-ref", "-d", COPY]), &[])?;
        }

        received
    }

    fn store_received(
        &self,
        copy: &str,
        has_earlier: bool,
        from: &mut (impl Read + Send),
    ) -> Result<()> {
        let mut command = self.git();
        command.args(["index-pack", "--fix-thin", "--stdin"]);
        stream(&mut command, None, from, &mut io::sink())?;
        let arguments = ["rev-list", "--objects", "--quiet", copy, "--not", COPY];
        let known = if has_earlier { 6 } else { 4 };
        run(self.git().args(&arguments[..known]), &[])?;
        self.description(copy)?;
        self.keep(copy)
    }

    /// Makes a new folder from the newest copy, which has to be whole. What was not
    /// committed is still not committed there, and nothing is staged. After a failure
    /// the folder is gone again.
    pub fn restore(&self, folder: &Path) -> Result<Restored> {
        let _in_use = self.open()?;
        let _aside = SetAside::new(&self.store)?;
        let copy = self.newest()?.ok_or(CopyError::NoCopy)?;
        let description = self.description(&copy)?;
        if let Some(around) = folder.parent() {
            fs::create_dir_all(around)?;
        }

        match fs::create_dir(folder) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Err(CopyError::AlreadyThere);
            }
            created => created?,
        }

        let restored = self.fill(folder, &copy, &description);
        match restored {
            Ok(folder) => Ok(Restored {
                folder,
                description,
            }),
            Err(error) => {
                fs::remove_dir_all(folder)?;
                Err(error)
            }
        }
    }

    fn description(&self, copy: &str) -> Result<Description> {
        let message = run(self.git().args(["cat-file", "commit", copy]), &[])?;
        let start = message.windows(2).position(|two| two == b"\n\n");
        let message = start.map_or(&[][..], |start| &message[start + 2..]);
        let description: Description = serde_json::from_slice(message)?;
        if let Some(repository) = &description.repository {
            repository.commit.as_deref().map(check_id).transpose()?;
            if repository.remotes.iter().any(|(_, at)| at.starts_with('-')) {
                return Err(CopyError::Malformed);
            }
        }

        Ok(description)
    }

    /// Returns the chat's folder within `folder`.
    fn fill(&self, folder: &Path, copy: &str, description: &Description) -> Result<PathBuf> {
        for arguments in [&["read-tree", copy][..], &["checkout-index", "-a"]] {
            let mut command = self.git();
            command
                .env("GIT_WORK_TREE", folder)
                .env("GIT_INDEX_FILE", self.store.join("restored-index"))
                .current_dir(folder)
                .args(arguments);
            run(&mut command, &[])?;
        }

        if let Some(repository) = &description.repository {
            self.restore_repository(folder, repository)?;
        }

        let mut chat_folder = folder.to_owned();
        for part in description.subfolder.components() {
            let Component::Normal(name) = part else {
                return Err(CopyError::OutsideFolder);
            };
            chat_folder.push(name);
            match about(&chat_folder)? {
                Some(found) if found.is_dir() => {}
                Some(_) => return Err(CopyError::OutsideFolder),
                None => fs::create_dir(&chat_folder)?,
            }
        }

        Ok(chat_folder)
    }

    fn restore_repository(&self, folder: &Path, repository: &Repository) -> Result<()> {
        let git = |arguments: &[&OsStr]| {
            let mut command = quiet_git();
            command.env("GIT_ALLOW_PROTOCOL", "file");
            command.current_dir(folder).args(arguments);
            run(&mut command, &[]).map(drop)
        };
        git(&["init".as_ref(), "-q".as_ref()])?;
        if let Some(branch) = &repository.branch {
            let branch = format!("refs/heads/{branch}");
            git(&["symbolic-ref", "HEAD", &branch].map(OsStr::new))?;
        }

        if let Some(commit) = &repository.commit {
            let store = self.store.as_os_str();
            let fetch = ["fetch", "-q", "--no-tags"].map(OsStr::new);
            git(&[&fetch[..], &[store, OsStr::new(COPY)]].concat())?;
            let deref = match repository.branch {
                Some(_) => "--deref",
                None => "--no-deref",
            };
            git(&["update-ref", deref, "HEAD", commit].map(OsStr::new))?;
            git(&["read-tree", commit].map(OsStr::new))?;
        }

        let mut named = BTreeSet::new();
        for (name, address) in &repository.remotes {
            let key = format!("remote.{name}.url");
            git(&["config", "--add", &key, address].map(OsStr::new))?;
            if named.insert(name) {
                let key = format!("remote.{name}.fetch");
                let branches = format!("+refs/heads/*:refs/remotes/{name}/*");
                git(&["config", "--add", &key, &branches].map(OsStr::new))?;
            }
        }

        Ok(())
    }

    /// Makes the store if there is none, and keeps others out while the result
    /// lives.
    fn open(&self) -> Result<File> {
        fs::create_dir_all(&self.store)?;
        let in_use = File::create(self.store.join("runtime.lock"))?;
        in_use.lock()?;
        for lock in LOCKS {
            match fs::remove_file(self.store.join(lock)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
        }

        rename_if_there(&self.store.join(SET_ASIDE), &self.store.join(BORROWED))?;
        let attributes = self.store.join(ATTRIBUTES_OF_STORE);
        if !attributes.exists() {
            run(self.git().args(["init", "-q", "--bare"]), &[])?;
            fs::create_dir_all(self.store.join("info"))?;
            fs::write(attributes, NO_CONVERSION)?;
        }

        Ok(in_use)
    }

    /// Uses the repository's commits without copying them, and ignores the same
    /// files as it does.
    fn borrow_from(&self, source: &Source, data_folder: &Path, mut ignored: Vec<u8>) -> Result<()> {
        let ignores_case = match &source.git {
            Some(git) => git.setting("core.ignoreCase")?,
            None => "false".to_owned(),
        };
        run(
            self.git()
                .args(["config", "core.ignoreCase", &ignores_case]),
            &[],
        )?;
        let mut objects = Vec::new();
        if let Some(git) = &source.git {
            objects = git.shared.join("objects").into_os_string().into_vec();
            objects.push(b'\n');
            ignored.push(b'\n');
            ignored.extend(read_if_there(&git.shared.join("info/exclude"))?);
        }

        if let Ok(own_files) = data_folder.strip_prefix(&source.top) {
            ignored.extend(b"\n/");
            for byte in own_files.as_os_str().as_bytes() {
                if b"\\*?[ ".contains(byte) {
                    ignored.push(b'\\');
                }

                ignored.push(*byte);
            }

            ignored.extend(b"/\n");
        }

        fs::write(self.store.join(BORROWED), objects)?;
        fs::write(self.store.join("info/exclude"), ignored)?;
        Ok(())
    }

    /// Brings the store's list of files up to date, and notes what was left out.
    fn add_changes(
        &self,
        source: &Source,
        data_folder: &Path,
        tracked: &Tracked,
        description: &mut Description,
    ) -> Result<()> {
        for file in tracked.overlooked.keys() {
            match about(&source.top.join(path(file))) {
                Ok(Some(_)) => description.ignored.push(name(file)),
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    description.unreadable.push(name(file));
                }
                Err(error) => return Err(error.into()),
            }
        }

        let listing = ["ls-files", "-omz", "--exclude-standard"];
        let mut command = self.command_within(source);
        let (changed, warnings) = run_noting(command.args(listing), &[])?;
        description.warnings.extend(warnings);
        let changed: BTreeSet<&[u8]> = split(&changed).collect();
        let has_commit = description
            .repository
            .as_ref()
            .is_some_and(|repository| repository.commit.is_some());
        let mut total = 0;
        if !has_commit {
            for file in split(&self.within(source, &["ls-files", "-z"])?) {
                if !changed.contains(file)
                    && let Ok(Some(about)) = about(&source.top.join(path(file)))
                {
                    total += about.len();
                }
            }
        }

        let mut added = Vec::new();
        let mut removed = Vec::new();
        for file in changed {
            let full = source.top.join(path(file));
            if source.is_runtimes(file, data_folder) || tracked.overlooked.contains_key(file) {
                continue;
            }

            if file.ends_with(b"/") {
                return Err(CopyError::NotCovered("a repository inside them"));
            }

            let found = readable(&full);
            let left_out = match &found {
                Ok(Some(about)) if about.len() > LARGEST_FILE => &mut description.too_large,
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    &mut description.unreadable
                }
                _ => {
                    let found = found?;
                    let is_behind_link = is_behind_link(&source.top, &full);
                    let list = match found {
                        Some(about) if !is_behind_link => {
                            total += about.len();
                            &mut added
                        }
                        _ => &mut removed,
                    };
                    list.extend_from_slice(file);
                    list.push(0);
                    continue;
                }
            };
            left_out.push(name(file));
            if !has_commit {
                removed.extend_from_slice(file);
                removed.push(0);
            }
        }

        if total > LARGEST_FOLDER {
            return Err(CopyError::TooLarge);
        }

        self.remove(source, &removed)?;
        let mut command = self.command_within(source);
        command.args(["update-index", "--add", "--remove", "--replace"]);
        let (_, warnings) = run_noting(command.args(["-z", "--stdin"]), &added)?;
        description.warnings.extend(warnings);
        description.warnings.truncate(NAMED_AT_MOST);
        Ok(())
    }

    /// Has Git overlook the same files here as in the repository, with what is
    /// staged for them. Git reads any ignore list among them from there.
    fn overlook(&self, source: &Source, tracked: &Tracked) -> Result<()> {
        let here = Tracked::read(&self.within(source, &["ls-files", "-vsz"])?);
        let mut staged = Vec::new();
        let mut overlooked = Vec::new();
        for (file, about) in &tracked.overlooked {
            staged.extend([about, &b"\t"[..], file, b"\0"].concat());
            overlooked.extend([file, &b"\0"[..]].concat());
        }

        let no_longer = here.overlooked.keys();
        let no_longer = no_longer.filter(|file| !tracked.overlooked.contains_key(*file));
        let no_longer: Vec<u8> = no_longer
            .flat_map(|file| [file, &b"\0"[..]].concat())
            .collect();
        let changes = [
            (&["-z", "--index-info"][..], staged),
            (&["--skip-worktree", "-z", "--stdin"], overlooked),
            (&["--no-skip-worktree", "-z", "--stdin"], no_longer),
        ];
        for (change, files) in changes {
            let mut command = self.command_within(source);
            run(command.arg("update-index").args(change), &files)?;
        }

        Ok(())
    }

    fn remove(&self, source: &Source, files: &[u8]) -> Result<()> {
        let mut command = self.command_within(source);
        command.args(["update-index", "--force-remove", "-z", "--stdin"]);
        run(&mut command, files).map(drop)
    }

    fn keep(&self, copy: &str) -> Result<()> {
        run(self.git().args(["update-ref", COPY, copy]), &[])?;
        run(self.git().args(["gc", "--auto", "--quiet"]), &[]).map(drop)
    }

    /// Whether `held` can serve as what a sender of `copy` leaves out.
    fn has(&self, held: &str, copy: &str) -> bool {
        let arguments = ["rev-list", "--objects", "--quiet", held, "--not", copy];
        run(self.git().args(arguments), &[]).is_ok()
    }

    fn is_complete(&self, copy: &str) -> bool {
        let arguments = ["rev-list", "--objects", "--quiet", copy];
        run(self.git().args(arguments), &[]).is_ok()
    }

    fn within(&self, source: &Source, arguments: &[&str]) -> Result<Vec<u8>> {
        run(self.command_within(source).args(arguments), &[])
    }

    fn command_within(&self, source: &Source) -> Command {
        let mut command = self.git();
        command
            .env("GIT_WORK_TREE", &source.top)
            .env("GIT_INDEX_FILE", self.store.join("index"))
            .current_dir(&source.top);
        command
    }

    fn git(&self) -> Command {
        let mut command = quiet_git();
        command.env("GIT_DIR", &self.store).args([
            "-c",
            "core.bare=false",
            "-c",
            "gc.autoDetach=false",
        ]);
        command
    }
}

impl Source {
    /// A folder inside `data_folder` is Runtime's own, and never part of a
    /// repository around it.
    fn find(folder: &Path, data_folder: &Path) -> Result<Self> {
        let folder = fs::canonicalize(folder)?;
        let is_own = folder.starts_with(data_folder);
        let mut around = folder
            .ancestors()
            .take_while(|around| !is_own || *around != data_folder);
        let Some(top) = around.find(|around| File::open(around.join(".git")).is_ok()) else {
            return Ok(Self {
                top: folder,
                subfolder: PathBuf::new(),
                git: None,
            });
        };
        let ask = |question: &str| {
            let mut command = quiet_git();
            command.current_dir(&folder);
            command.args(["rev-parse", "--path-format=absolute", question]);
            let answer = run(&mut command, &[])?;
            Ok::<_, CopyError>(path(answer.strip_suffix(b"\n").unwrap_or(&answer)))
        };
        if ask("--show-toplevel")? != top {
            return Err(CopyError::NotCovered("Git data kept away from their files"));
        }

        Ok(Self {
            subfolder: folder.strip_prefix(top).unwrap_or(&folder).to_owned(),
            git: Some(GitData {
                top: top.to_owned(),
                own: ask("--git-dir")?,
                shared: ask("--git-common-dir")?,
            }),
            top: top.to_owned(),
        })
    }

    /// Whether a file of this folder is one that Runtime keeps for itself.
    fn is_runtimes(&self, file: &[u8], data_folder: &Path) -> bool {
        !self.top.starts_with(data_folder) && self.top.join(path(file)).starts_with(data_folder)
    }

    /// The person's list of files to ignore in every folder. Refuses it, and
    /// their list of attributes, if Git would wait for ever to read one.
    fn lists_for_every_folder(&self) -> Result<Vec<u8>> {
        list_for_every_folder(&self.top, ATTRIBUTES)?;
        list_for_every_folder(&self.top, IGNORED)
    }
}

/// A person's setting that names a list, and where the list usually is.
type PersonsList = (&'static str, &'static str);
const ATTRIBUTES: PersonsList = ("core.attributesFile", "git/attributes");
const IGNORED: PersonsList = ("core.excludesFile", "git/ignore");

fn list_for_every_folder(top: &Path, (setting, usual): PersonsList) -> Result<Vec<u8>> {
    let mut command = git();
    command.current_dir(top);
    command.args(["config", "--type=path", "--default", "", "--get", setting]);
    let chosen = run(&mut command, &[])?;
    let chosen = chosen.strip_suffix(b"\n").unwrap_or(&chosen);
    let file = if chosen.is_empty() {
        settings_folder().map(|folder| folder.join(usual))
    } else {
        Some(top.join(path(chosen)))
    };
    file.map_or(Ok(Vec::new()), |file| read_if_there(&file))
}

/// Makes a home folder with the Git settings of the person that matter for a copy,
/// for a Git that must not see their real one.
pub fn make_home_for_git(home: &Path) -> Result<()> {
    let settings = home.join(SETTINGS_FOLDER);
    fs::create_dir_all(settings.join("git"))?;
    for list in [ATTRIBUTES, IGNORED] {
        let (_, usual) = list;
        let content = list_for_every_folder(Path::new("/"), list)?;
        fs::write(settings.join(usual), content)?;
    }

    let mut command = git();
    command
        .current_dir("/")
        .args(["config", "-z", "--get-regexp"]);
    let filters = run(command.arg(FILTERS), &[]).unwrap_or_default();
    let keys = split(&filters).filter_map(|setting| setting.split(|byte| *byte == b'\n').next());
    for key in keys {
        let mut command = quiet_git();
        command
            .arg("config")
            .arg("--file")
            .arg(home.join(".gitconfig"));
        run(command.arg(OsStr::from_bytes(key)).arg("cat"), &[])?;
    }

    Ok(())
}

impl Tracked {
    /// Reads the output of `git ls-files -vsz`.
    fn read(listing: &[u8]) -> Self {
        let mut tracked = Self::default();
        for line in split(listing) {
            let Some(tab) = line.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            let (state, about) = line[..tab].split_at(tab.min(2));
            let file = line[tab + 1..].to_vec();
            if state == b"S " || state[0].is_ascii_lowercase() {
                tracked.overlooked.insert(file.clone(), about.to_vec());
            }

            tracked.files.insert(file);
        }

        tracked
    }
}

impl GitData {
    fn describe(&self) -> Result<Repository> {
        if UNFINISHED.iter().any(|name| self.own.join(name).exists()) {
            return Err(CopyError::Unfinished);
        }

        let partial = r"^(extensions\.partialclone|remote\..*\.promisor)$";
        let is_partial = !self.settings(quiet_git(), partial).is_empty();
        if is_partial || self.shared.join("shallow").exists() {
            return Err(CopyError::NotCovered("only part of their history"));
        }

        self.refuse_filters()?;
        let ask = |arguments: &[&str]| run(self.command(quiet_git()).args(arguments), &[]);
        if text(ask(&["rev-parse", "--show-object-format"])?) != "sha1" {
            return Err(CopyError::NotCovered("SHA-256 repositories"));
        }

        let head = ask(&["symbolic-ref", "-q", "HEAD"]).map(text);
        let branch = head.ok().and_then(|head| {
            let branch = head.strip_prefix("refs/heads/")?;
            Some(branch.to_owned())
        });
        let commit = match ask(&["rev-parse", "-q", "--verify", "HEAD"]) {
            Ok(_) => Some(text(ask(&["rev-parse", "--verify", "HEAD^{commit}"])?)),
            Err(error) => {
                ask(&["for-each-ref", "--count=1"])?;
                let had_a_commit = |branch: &String| {
                    let mut traces = ["refs/heads", "logs/refs/heads"].into_iter();
                    traces.any(|trace| self.shared.join(trace).join(branch).exists())
                };
                if branch.as_ref().is_none_or(had_a_commit) {
                    return Err(error);
                }

                None
            }
        };
        let remotes = self.settings(quiet_git(), r"^remote\..*\.url$");
        Ok(Repository {
            commit,
            branch,
            remotes: split(&remotes).filter_map(remote).collect(),
        })
    }

    /// A filter such as Git LFS or git-crypt makes the files differ from what
    /// is committed, and the other machine may not have it.
    fn refuse_filters(&self) -> Result<()> {
        let filters = self.settings(git(), FILTERS);
        let filters: BTreeSet<&[u8]> = split(&filters)
            .filter_map(|setting| setting.split(|byte| *byte == b'\n').next())
            .filter_map(|key| key.strip_prefix(b"filter."))
            .filter_map(|key| Some(&key[..key.iter().rposition(|byte| *byte == b'.')?]))
            .collect();
        if filters.is_empty() {
            return Ok(());
        }

        let listing = ["ls-files", "-coz", "--exclude-standard"];
        let files = run(self.command(git()).args(listing), &[])?;
        let mut command = self.command(git());
        let used = run(
            command.args(["check-attr", "-z", "--stdin", "filter"]),
            &files,
        )?;
        let mut used = used.split(|byte| *byte == 0).skip(2).step_by(3);
        if used.any(|filter| filters.contains(filter)) {
            return Err(CopyError::NotCovered(
                "Git filters, such as LFS or git-crypt",
            ));
        }

        Ok(())
    }

    fn tracked(&self) -> Result<Tracked> {
        let mut command = self.command(quiet_git());
        let listing = run(command.args(["ls-files", "-vsz"]), &[])?;
        Ok(Tracked::read(&listing))
    }

    /// Whether a setting is on, as `true` or `false`.
    fn setting(&self, name: &str) -> Result<String> {
        let mut command = self.command(quiet_git());
        command.args(["config", "--type=bool", "--default", "false", "--get", name]);
        run(&mut command, &[]).map(text)
    }

    /// Each matching setting as its key, a line break and its value.
    fn settings(&self, git: Command, pattern: &str) -> Vec<u8> {
        let mut command = self.command(git);
        command.args(["config", "-z", "--get-regexp", pattern]);
        run(&mut command, &[]).unwrap_or_default()
    }

    fn command(&self, mut git: Command) -> Command {
        git.env("GIT_DIR", &self.own)
            .env("GIT_WORK_TREE", &self.top)
            .current_dir(&self.top);
        git
    }
}

/// Git takes anything that starts with a dash for an option.
fn check_id(commit: &str) -> Result<()> {
    let is_id = commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit());
    is_id.then_some(()).ok_or(CopyError::Malformed)
}

fn remote(setting: &[u8]) -> Option<(String, String)> {
    let setting = std::str::from_utf8(setting).ok()?;
    let (key, address) = setting.split_once('\n')?;
    let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
    Some((name.to_owned(), without_login(address)))
}

/// Keeps the user name of an SSH address, which is not a secret and is needed.
fn without_login(address: &str) -> String {
    let Some((scheme, rest)) = address.split_once("://") else {
        return address.to_owned();
    };
    let host_ends = rest.find('/').unwrap_or(rest.len());
    let Some(login_ends) = rest[..host_ends].rfind('@') else {
        return address.to_owned();
    };
    let user = rest[..login_ends].split(':').next().unwrap_or_default();
    let host = &rest[login_ends + 1..];
    if scheme.ends_with("ssh") {
        return format!("{scheme}://{user}@{host}");
    }

    format!("{scheme}://{host}")
}

fn settings_folder() -> Option<PathBuf> {
    let chosen = env::var_os("XDG_CONFIG_HOME").filter(|folder| !folder.is_empty());
    let usual = || env::home_dir().map(|home| home.join(SETTINGS_FOLDER));
    chosen.map(PathBuf::from).or_else(usual)
}

/// Git would wait for ever for someone to write to a pipe that it takes for one
/// of its own files.
fn refuse_pipes(top: &Path) -> Result<()> {
    let mut folders = vec![top.to_owned()];
    while let Some(folder) = folders.pop() {
        let is_gits = folder
            .strip_prefix(top)
            .is_ok_and(|it| it.starts_with(".git"));
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = entry.file_name();
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_fifo()
                && (is_gits || name == ".gitignore" || name == ".gitattributes")
            {
                return Err(CopyError::NotCovered(UNREADABLE_LIST));
            }
        }
    }

    Ok(())
}

/// Opens a pipe without waiting for someone to write to it.
pub fn open_at_once(file: &Path) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(rustix::fs::open(file, flags, Mode::empty())?.into())
}

fn rename_if_there(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        renamed => renamed,
    }
}

/// A list of ignored files or attributes. Git takes a folder or a device such as
/// `/dev/null` for an empty one.
fn read_if_there(file: &Path) -> Result<Vec<u8>> {
    let list = match open_at_once(file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        list => list?,
    };
    let about = list.metadata()?;
    if about.is_dir() || about.file_type().is_char_device() {
        return Ok(Vec::new());
    }

    if !about.is_file() || about.len() > LARGEST_IGNORE_LIST {
        return Err(CopyError::NotCovered(UNREADABLE_LIST));
    }

    let mut content = Vec::new();
    list.take(LARGEST_IGNORE_LIST).read_to_end(&mut content)?;
    Ok(content)
}

/// Nothing for a file that is gone by now.
fn about(file: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(file) {
        Ok(about) => Ok(Some(about)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// As [`about`], but fails for a file that cannot be read, such as a pipe.
fn readable(file: &Path) -> io::Result<Option<fs::Metadata>> {
    let about = about(file)?;
    match about.as_ref().map(fs::Metadata::file_type) {
        Some(kind) if kind.is_file() => drop(open_at_once(file)?),
        Some(kind) if !kind.is_symlink() && !kind.is_dir() => {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        _ => {}
    }

    Ok(about)
}

fn is_behind_link(top: &Path, file: &Path) -> bool {
    let mut around = file.ancestors().skip(1);
    around
        .by_ref()
        .take_while(|folder| *folder != top)
        .any(Path::is_symlink)
}

fn canonical(folder: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    fs::canonicalize(folder)
}

fn name(file: &[u8]) -> String {
    String::from_utf8_lossy(file).into_owned()
}

fn split(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    list.split(|byte| *byte == 0)
        .filter(|item| !item.is_empty())
}

fn path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsString::from_vec(bytes.to_vec()))
}

fn text(output: Vec<u8>) -> String {
    String::from_utf8_lossy(&output).trim_end().to_owned()
}

/// The full path of the Git that this process uses, which stays the same: `chosen`,
/// or the first one in `PATH`. An agent that may change a folder of `PATH` could
/// add another one later.
pub fn git_program(chosen: Option<PathBuf>) -> &'static Path {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        let found = chosen.or_else(|| find_on_path("git"));
        found.unwrap_or_else(|| USUAL_GIT.into())
    })
}

/// Git with the person's settings. It never runs a command that a repository
/// names, and never fetches anything.
fn git() -> Command {
    let mut command = Command::new(git_program(None));
    for (name, _) in env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }

    command
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["-c", "core.fsmonitor=false"])
        .args(["-c", "core.hooksPath=/dev/null"]);
    command
}

/// Git without the person's settings, so that they cannot change the outcome.
fn quiet_git() -> Command {
    let mut command = git();
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "core.excludesFile=/dev/null"]);
    for role in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{role}_NAME"), "Mycelium Runtime")
            .env(format!("GIT_{role}_EMAIL"), "runtime@example.com")
            .env(format!("GIT_{role}_DATE"), "@0 +0000");
    }

    command
}

fn run(command: &mut Command, input: &[u8]) -> Result<Vec<u8>> {
    let (output, _) = run_noting(command, input)?;
    Ok(output)
}

/// Also returns what Git complained about although it went on.
fn run_noting(command: &mut Command, input: &[u8]) -> Result<(Vec<u8>, Vec<String>)> {
    let mut output = Vec::new();
    let complaints = stream(command, Some(LONGEST_COMMAND), &mut { input }, &mut output)?;
    let complaints = complaints.lines().map(str::to_owned).collect();
    Ok((output, complaints))
}

fn stream(
    command: &mut Command,
    limit: Option<Duration>,
    input: &mut (impl Read + Send),
    output: &mut impl Write,
) -> Result<String> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => CopyError::GitMissing,
            _ => error.into(),
        })?;
    let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (Some(mut to_child), Some(mut from_child), Some(mut errors)) = pipes else {
        return Err(io::Error::other("git has no pipes").into());
    };
    let (finished, is_finished) = mpsc::channel::<()>();
    let overdue = &mut child;
    let (fed, written, message) = thread::scope(|scope| {
        if let Some(limit) = limit {
            scope.spawn(move || {
                if is_finished.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
                    let _ = overdue.kill();
                }
            });
        }

        let feeding = scope.spawn(move || io::copy(input, &mut to_child));
        let complaining = scope.spawn(move || {
            let mut message = Vec::new();
            errors.read_to_end(&mut message).map(|_| message)
        });
        let written = io::copy(&mut from_child, output);
        drop(from_child);
        let results = (feeding.join(), written, complaining.join());
        drop(finished);
        results
    });
    let status = child.wait()?;
    let message = message.map_err(|_| io::Error::other("git's errors were not read"))??;
    let message = text(message);
    if !status.success() {
        let arguments: Vec<_> = command.get_args().map(OsStr::to_string_lossy).collect();
        let is_setting = |argument: &str| argument == "-c" || argument.contains('=');
        let name = arguments.iter().find(|argument| !is_setting(argument));
        return Err(CopyError::Git {
            command: name.map(ToString::to_string).unwrap_or_default(),
            message: if message.is_empty() {
                status.to_string()
            } else {
                message
            },
        });
    }

    written?;
    fed.map_err(|_| io::Error::other("git's input was not written"))??;
    Ok(message)
}
