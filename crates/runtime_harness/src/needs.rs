//! What an agent program has to reach, whatever a policy says.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

use runtime_protocol::{
    id::ModelId,
    providers::{ANTHROPIC, MISTRAL, OPENAI, OPENCODE},
};

use crate::{
    harness::Harness,
    login::{self, ProviderLogin, read_from_opencode},
    setup::set_environment,
    spec::Spec,
};

/// The first line of a program that another program runs is shorter.
const LONGEST_LINE: u64 = 4096;
/// A program that another program runs, and so on.
const MOST_PROGRAMS: usize = 8;

/// A sandbox has to open these to the agent, beside [`Spec::variables`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Needs {
    /// Where the program is, and settings it only reads.
    pub read: Vec<PathBuf>,
    /// Its settings, sessions and caches, and its login if that is not hidden.
    pub change: Vec<PathBuf>,
    /// Its provider and where it signs in, if it uses its own login.
    pub sites: BTreeSet<String>,
    /// Its provider, if the login is hidden. None of these is in `sites`.
    pub logins: Vec<ProviderLogin>,
    /// Where it listens on this machine, from [`Spec::port`].
    pub ports: BTreeSet<u16>,
}

impl Spec {
    /// What the agent needs on this machine. It can change its own settings, and
    /// read the sessions of other chats in the same [`login`](Self::login) folder. Some
    /// paths may not exist.
    pub fn needs(&self) -> Needs {
        let mut environment: BTreeMap<_, _> = env::vars_os().collect();
        set_environment(self, &mut environment);
        let places = Places::of(self.harness, &environment);
        let program = self.harness.find_program(self.program.as_deref());
        let mut read = program.map_or_else(|_| Vec::new(), |program| parts_of(&program));
        read.extend(places.settings);
        read.extend(places.read);
        let mut change = places.folders;
        change.extend(places.files);
        let is_open = |login: &&PathBuf| change.iter().any(|folder| login.starts_with(folder));
        let shared_login = self.shared_login.iter().find(|login| !is_open(login));
        change.extend(shared_login.cloned());

        let model = self.model.as_ref();
        let (sites, logins) = match (&self.provider, &self.hidden_login) {
            (Some(_), _) => (BTreeSet::new(), Vec::new()),
            (None, None) => (sites(self.harness, model), Vec::new()),
            (None, Some(hidden)) => {
                let logins = login::needed(self.harness, hidden, model);
                (sites_beside(self.harness, &logins), logins)
            }
        };
        let port = self.port.filter(|_| self.harness == Harness::OpenCode);
        Needs {
            read,
            change,
            sites,
            logins,
            ports: port.into_iter().collect(),
        }
    }
}

/// Where an agent keeps what it has.
#[derive(Default)]
pub(crate) struct Places {
    /// It makes files in these.
    folders: Vec<PathBuf>,
    files: Vec<PathBuf>,
    /// It only reads these, but does not start if it cannot make them.
    settings: Vec<PathBuf>,
    read: Vec<PathBuf>,
}

impl Places {
    pub(crate) fn of(harness: Harness, environment: &BTreeMap<OsString, OsString>) -> Self {
        let home = variable(environment, "HOME").map(PathBuf::from);
        let below = |name: &str, default: &str, folder: &str| {
            let base = variable(environment, name).map(PathBuf::from);
            let base = base.or_else(|| Some(home.as_ref()?.join(default)))?;
            Some(base.join(folder))
        };
        let own = own_folder(harness, environment);
        let at_home = |name: &str| home.as_ref().map(|home| home.join(name));
        let (folders, files, settings, read) = match harness {
            Harness::ClaudeCode => {
                let has_folder = variable(environment, "CLAUDE_CONFIG_DIR").is_some();
                let settings = at_home(".claude.json").filter(|_| !has_folder);
                (vec![own], vec![settings], vec![], vec![])
            }
            Harness::Codex | Harness::Vibe => (vec![own], vec![], vec![], vec![at_home(".agents")]),
            Harness::OpenCode => (
                vec![
                    own.map(|own| own.join("opencode")),
                    below("XDG_STATE_HOME", ".local/state", "opencode"),
                    below("XDG_CACHE_HOME", ".cache", "opencode"),
                ],
                vec![],
                vec![below("XDG_CONFIG_HOME", ".config", "opencode")],
                vec![],
            ),
            Harness::Mock => (vec![], vec![], vec![], vec![]),
        };
        let found = |paths: Vec<Option<PathBuf>>| paths.into_iter().flatten().collect();
        Self {
            folders: found(folders),
            files: found(files),
            settings: found(settings),
            read: found(read),
        }
    }

    pub(crate) fn make_folders(&self) -> io::Result<()> {
        let mut folders = self.folders.iter().chain(&self.settings);
        folders.try_for_each(fs::create_dir_all)
    }
}

/// The folder that [`Spec::login`] replaces.
pub(crate) fn own_folder(
    harness: Harness,
    environment: &BTreeMap<OsString, OsString>,
) -> Option<PathBuf> {
    let (name, default) = match harness {
        Harness::ClaudeCode => ("CLAUDE_CONFIG_DIR", ".claude"),
        Harness::Codex => ("CODEX_HOME", ".codex"),
        Harness::OpenCode => ("XDG_DATA_HOME", ".local/share"),
        Harness::Vibe => ("VIBE_HOME", ".vibe"),
        Harness::Mock => return None,
    };
    let folder = variable(environment, name).map(PathBuf::from);
    folder.or_else(|| Some(Path::new(variable(environment, "HOME")?).join(default)))
}

/// A variable that is set to nothing counts as not set.
pub(crate) fn variable<'a>(
    environment: &'a BTreeMap<OsString, OsString>,
    name: &str,
) -> Option<&'a OsString> {
    let value = environment.get(&OsString::from(name));
    value.filter(|value| !value.is_empty())
}

fn sites(harness: Harness, model: Option<&ModelId>) -> BTreeSet<String> {
    let sites = match harness {
        Harness::ClaudeCode => [ANTHROPIC.sites, &["claude.ai", "platform.claude.com"]].concat(),
        Harness::Codex => OPENAI.sites.to_vec(),
        Harness::OpenCode => {
            let mut sites = vec!["models.dev"];
            sites.extend(OPENCODE.sites);
            let prefix = model.and_then(|model| model.as_str().split('/').next());
            if let Some(provider) = prefix.and_then(read_from_opencode) {
                sites.extend(provider.sites);
            }

            sites
        }
        Harness::Vibe => [MISTRAL.sites, &["auth.mistral.ai", "console.mistral.ai"]].concat(),
        Harness::Mock => vec![],
    };
    sites.into_iter().map(str::to_owned).collect()
}

/// What an agent asks without its login.
fn sites_beside(harness: Harness, logins: &[ProviderLogin]) -> BTreeSet<String> {
    let sites: &[&str] = match harness {
        Harness::OpenCode => &["models.dev", OPENCODE.host],
        Harness::ClaudeCode | Harness::Codex | Harness::Vibe | Harness::Mock => &[],
    };
    let has_login = |site: &str| {
        let mut logins = logins.iter();
        logins.any(|login| login.address.strip_prefix("https://") == Some(site))
    };
    let sites = sites.iter().filter(|site| !has_login(site));
    sites.map(|site| (*site).to_owned()).collect()
}

/// A program with what is installed beside it, and the programs that run it.
fn parts_of(program: &Path) -> Vec<PathBuf> {
    let mut parts = Vec::new();
    let mut next = Some(program.to_owned());
    while let Some(program) = next.take()
        && parts.len() < MOST_PROGRAMS
    {
        let Ok(file) = program.canonicalize() else {
            break;
        };
        next = interpreter(&file);
        parts.push(installation(&program).unwrap_or_else(|| program.clone()));
        parts.push(installation(&file).unwrap_or(file));
    }

    parts.sort();
    parts.dedup();
    parts
}

/// The folder an npm package or a Python is installed in.
fn installation(program: &Path) -> Option<PathBuf> {
    let packages = program
        .ancestors()
        .filter(|it| it.ends_with("node_modules"));
    if let Some(packages) = packages.last() {
        return Some(packages.to_owned());
    }

    let folder = program.parent()?.parent()?;
    let is_python = program.file_name()?.to_str()?.starts_with("python");
    let is_environment = folder.join("pyvenv.cfg").is_file();
    let is_alone = !["/", "/usr", "/usr/local"]
        .iter()
        .any(|it| folder == Path::new(it));
    (is_environment || is_python && is_alone).then(|| folder.to_owned())
}

/// The program that the first line of a script names.
fn interpreter(script: &Path) -> Option<PathBuf> {
    let mut line = Vec::new();
    let mut file = BufReader::new(File::open(script).ok()?.take(LONGEST_LINE));
    file.read_until(b'\n', &mut line).ok()?;
    let line = String::from_utf8(line).ok()?;
    let mut words = line.strip_prefix("#!")?.split_whitespace();
    let program = PathBuf::from(words.next()?);
    if !program.ends_with("env") {
        return Some(program);
    }

    let name = words.find(|word| !word.starts_with('-'))?;
    let folders = env::var_os("PATH")?;
    let programs = env::split_paths(&folders).map(|folder| folder.join(name));
    programs.into_iter().find(|program| program.is_file())
}
