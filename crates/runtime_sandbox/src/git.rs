//! Git stops if it may not read a file with settings that exists, or a list of files to
//! ignore. An agent that cannot open one of them gets settings that leave it out. In place
//! of the person's own it gets only who they are, because the real ones can hold a token.

use std::{
    env, fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::given;

const IDENTITY: [&str; 2] = ["user.name", "user.email"];
/// Has Git leave out the settings of the whole machine.
const NO_SETTINGS: &str = "GIT_CONFIG_NOSYSTEM";
/// Where Git looks for what holds on the whole machine, unless it was built for another
/// place, and the variable that has it leave each out.
const OF_THE_MACHINE: [(&str, &str); 2] = [
    ("/etc/gitconfig", NO_SETTINGS),
    ("/etc/gitattributes", "GIT_ATTR_NOSYSTEM"),
];
/// The lists that Git reads for every repository, with the setting that names each and
/// where it is without one.
const LISTS: [(&str, &str); 2] = [
    ("core.excludesFile", "ignore"),
    ("core.attributesFile", "attributes"),
];

/// What an agent's Git has to do without.
#[derive(Default)]
pub struct Closed {
    /// The variables that have Git leave out what holds on the whole machine.
    machine: Vec<&'static str>,
    /// The person's settings.
    person: bool,
    /// The settings that name a list.
    lists: Vec<&'static str>,
}

impl Closed {
    /// `git` is asked which lists the person chose.
    pub fn new(git: Option<&Path>, is_open: impl Fn(&Path) -> bool) -> Self {
        let is_closed = |file: &PathBuf| file.canonicalize().is_ok_and(|file| !is_open(&file));
        let machine = OF_THE_MACHINE.into_iter();
        let machine = machine.filter(|(file, _)| is_closed(&file.into()));
        let machine: Vec<_> = machine.map(|(_, variable)| variable).collect();
        let reads_settings = !machine.contains(&NO_SETTINGS);
        let person = settings().iter().any(is_closed);
        let names_closed_list = |(setting, usual): &(&str, &str)| {
            let chosen = (!person).then(|| value(git?, &["--type=path", setting], reads_settings));
            match chosen.flatten() {
                Some(chosen) => is_closed(&chosen.into()),
                None => folders()
                    .iter()
                    .any(|folder| is_closed(&folder.join(usual))),
            }
        };
        let lists = LISTS.into_iter().filter(names_closed_list);

        Self {
            machine,
            person,
            lists: lists.map(|(setting, _)| setting).collect(),
        }
    }

    /// Whether the agent needs the file that [`Closed::write`] makes.
    pub fn needs_settings(&self) -> bool {
        self.machine.contains(&NO_SETTINGS) || self.person || !self.lists.is_empty()
    }

    /// What the agent's Git gets in its environment to leave out files of the machine.
    pub fn variables(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.machine.iter().map(|variable| (*variable, "1"))
    }

    /// Writes the settings that the agent gets as the person's.
    pub fn write(&self, git: Option<&Path>, to: &Path) -> io::Result<()> {
        match fs::remove_file(to) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }

        let identity = IDENTITY
            .iter()
            .filter_map(|key| Some((*key, value(git?, &[key], true)?)));
        let own = (!self.person).then(settings).into_iter().flatten();
        let own = own.map(|file| ("include.path", file.to_string_lossy().into_owned()));
        let lists = self
            .lists
            .iter()
            .map(|list| (*list, "/dev/null".to_owned()));
        let text: String = identity
            .chain(own)
            .chain(lists)
            .filter_map(|(key, value)| {
                let (section, name) = key.split_once('.')?;
                Some(format!("[{section}]\n\t{name} = {}\n", quoted(&value)))
            })
            .collect();

        fs::write(to, text)
    }
}

/// The person's own settings in the order in which Git reads them, where links are
/// followed.
fn settings() -> Vec<PathBuf> {
    let at_home = env::var_os("HOME").map(|home| Path::new(&home).join(".gitconfig"));
    let files = folders().into_iter().map(|folder| folder.join("config"));

    files
        .chain(at_home)
        .filter_map(|file| file.canonicalize().ok())
        .collect()
}

/// The folders of Git's settings. An agent may not get the variable that chooses the
/// second one, and its Git then looks in the first.
fn folders() -> Vec<PathBuf> {
    let usual = env::var_os("HOME").map(|home| Path::new(&home).join(".config"));
    let chosen = env::var_os("XDG_CONFIG_HOME").filter(|folder| !folder.is_empty());
    let chosen = chosen
        .map(PathBuf::from)
        .filter(|it| usual.as_ref() != Some(it));
    let folders = usual.iter().chain(&chosen);

    folders.map(|folder| folder.join("git")).collect()
}

/// Asked away from the chat's folder, whose settings the agent can change.
fn value(git: &Path, setting: &[&str], with_machine: bool) -> Option<String> {
    let mut command = Command::new(git);
    given::keep_from(&mut command);
    for (name, _) in env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }

    if !with_machine {
        command.env(NO_SETTINGS, "1");
    }

    let answer = command
        .args(["-c", "core.fsmonitor=false"])
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["config", "--null", "--get"])
        .args(setting)
        .current_dir("/")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|answer| answer.status.success())?;
    let value = String::from_utf8_lossy(&answer.stdout);

    Some(value.trim_end_matches('\0').to_owned())
}

fn quoted(value: &str) -> String {
    let value = value
        .replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('\n', r"\n");

    format!("\"{value}\"")
}
