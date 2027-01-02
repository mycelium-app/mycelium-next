//! Turns a policy into a `nono` profile.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fs,
    io::ErrorKind,
    net::IpAddr,
    path::{Component, Path, PathBuf},
};

use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::{
    commands::Offered,
    files::{
        graphics_devices, is_on_path, is_system, on_path, pnpm_locks, steps_to, whole_machine,
    },
    filter::{self, Ports},
    git, given,
    guard::{GitCertificates, Guard},
    login::{self, key_agent},
    settings::{
        CommandRule, Environment, Files, FolderUse, Internet, Login, LoginSource, OtherSites, Rule,
        Runner, Settings, SiteRule, TokenLogin,
    },
    sites::{Sites, is_valid},
    sockets::{self, Rules, Tcp, Unix, one},
};

/// Groups `nono` adds to every profile unless they are named here.
const UNWANTED_GROUPS: [&str; 10] = [
    "system_read_macos",
    "system_write_macos",
    "system_write_linux",
    "user_tools",
    "homebrew_macos",
    "homebrew_linux",
    "dangerous_commands",
    "dangerous_commands_macos",
    "dangerous_commands_linux",
    "unlink_protection",
];

/// Where NixOS keeps programs and the links to them.
const NIX_FOLDERS: [&str; 3] = ["/nix/store", "/run/current-system/sw", "/etc/profiles"];

/// What programs and compilers need of the system.
const SYSTEM_FOLDERS: [&str; 14] = [
    "/usr/bin",
    "/usr/sbin",
    "/usr/lib",
    "/usr/lib64",
    "/usr/libexec",
    "/usr/include",
    "/usr/share",
    "/usr/local/bin",
    "/usr/local/include",
    "/usr/local/lib",
    "/usr/local/lib64",
    "/etc/ssl",
    "/etc/pki",
    "/etc/alternatives",
];

const WRITABLE_DEVICES: [&str; 4] = ["/dev/null", "/dev/zero", "/dev/full", "/dev/tty"];

const BASIC_ENVIRONMENT: [&str; 10] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_*",
    "TZ",
    "TERM",
    "COLORTERM",
];

/// `nono` itself runs without these, so an agent that may see them gets them back.
pub const FOLDER_VARIABLES: [&str; 4] = [
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
];

/// With `bubblewrap`, `nono` gets another folder here than the agent.
pub const RUNTIME_FOLDER_VARIABLE: &str = "XDG_RUNTIME_DIR";

/// A name that never exists, for a list that must not be empty.
const NO_SITE: &str = "nothing.invalid";

/// The file with the rules for `guard.rs`, beside a caller's stand-ins.
pub const GUARD: &str = "guard.json";

/// Those that a chat may open, and none that a filter of another chat can have.
const OPEN_PORTS: sockets::Ports = (1024, *filter::PORTS.start() - 1);

const APPROVALS: &str = "runtime";

/// The server may first wait for the login to be renewed.
const AGENT_LOGIN_SECONDS: u32 = 60;
/// Some agents renew a login only seconds before it ends.
const AGENT_LOGIN_KEPT_SECONDS: u32 = 10;
/// Where Codex looks for the authorities that it trusts.
const CODEX_AUTHORITIES: &str = "CODEX_CA_CERTIFICATE";

/// The server decides how long a question may wait.
const APPROVAL_SECONDS: u32 = 24 * 60 * 60;

#[derive(Debug, Error)]
pub enum Refusal {
    #[error("the rule \"{rule}\" cannot be enforced: {reason}")]
    Rule { rule: String, reason: String },
    #[error("the sandbox sets the variable {0} itself, so an app cannot give it")]
    Variable(String),
    #[error("cannot list what is on this machine: {0}")]
    Files(#[from] std::io::Error),
}

fn refuse(rule: impl Into<String>, reason: impl Into<String>) -> Refusal {
    Refusal::Rule {
        rule: rule.into(),
        reason: reason.into(),
    }
}

/// The parts of the chat's private folder.
pub struct PrivateFolders {
    pub nono: PathBuf,
    pub tmp: PathBuf,
    pub login_questions: PathBuf,
    pub profile: PathBuf,
    /// What was found on the machine for the last start.
    pub found: PathBuf,
    /// Not empty once `nono` has started the guard.
    pub started: PathBuf,
    /// Where the supervisor of the agent's sockets waits.
    pub supervisor: PathBuf,
    /// What the agent's Git gets as the person's settings.
    pub git: PathBuf,
    /// What only the agent sees, and what only each command sees.
    agent: PathBuf,
    pub commands: PathBuf,
    pub command_profiles: PathBuf,
}

impl PrivateFolders {
    pub fn new(folder: &Path) -> Self {
        Self {
            nono: folder.join("nono"),
            tmp: folder.join("tmp"),
            login_questions: folder.join("ask"),
            profile: folder.join("profile.json"),
            found: folder.join("found.json"),
            started: folder.join("started"),
            supervisor: folder.join("sockets"),
            git: folder.join("gitconfig"),
            agent: folder.join("agent"),
            commands: folder.join("commands"),
            command_profiles: folder.join("profiles"),
        }
    }

    /// Where a caller finds the stand-ins of the commands.
    pub fn of(&self, caller: &Runner) -> PathBuf {
        match caller {
            Runner::Agent => self.agent.clone(),
            Runner::Command(name) => self.commands.join(name),
        }
    }
}

/// What the agent may open, apart from the parts of the system that all may.
pub struct Open {
    pub read: BTreeSet<PathBuf>,
    pub change: BTreeSet<PathBuf>,
    /// What of this no rule names. It was only found on the machine.
    pub found: Vec<PathBuf>,
    pub git: git::Closed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Network {
    /// Everything is allowed, so there is nothing to filter.
    Open,
    Off,
    Filtered,
}

pub struct Translator<'a> {
    settings: &'a Settings,
    private: &'a PrivateFolders,
    /// This program, which `ssh` runs to reach its site.
    this_program: PathBuf,
    commands: Vec<Command<'a>>,
    network: Network,
    supervision: Supervision,
    /// How many files the agent and its commands may open, or `None` for no limit.
    open_files: Option<u64>,
}

/// Who looks at the addresses that programs connect to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Supervision {
    /// `nono`, which cannot tell if they change after that. Programs then get no Unix
    /// sockets of their own.
    ByNono,
    /// We do. `knows_sockets` says whether we can tell those that a sandbox made, and
    /// `kernel_limits_ports` whether `nono` can have the kernel limit the ports as well.
    Own {
        knows_sockets: bool,
        kernel_limits_ports: bool,
    },
}

/// A command rule whose program is on this machine.
struct Command<'a> {
    name: &'a str,
    rule: &'a CommandRule,
    /// Its path before links are followed.
    called: PathBuf,
    program: PathBuf,
    /// `None` also if it cannot be read now, such as when signed out.
    login: Option<&'a Login>,
}

impl<'a> Translator<'a> {
    pub fn new(
        settings: &'a Settings,
        private: &'a PrivateFolders,
        this_program: PathBuf,
        supervision: Supervision,
        open_files: Option<u64>,
    ) -> Result<Self, Refusal> {
        check(settings, &this_program)?;
        let policy = &settings.policy;
        let mut commands = Vec::new();
        for (name, rule) in &policy.commands {
            let Some((called, program)) = program_of(name, rule)? else {
                continue;
            };
            let login = rule
                .login
                .as_ref()
                .filter(|login| login::check(login).is_ok());
            if login.is_none() && rule.login.is_some() {
                eprintln!("runtime_sandbox: {name} runs without its login, which cannot be read");
            }

            commands.push(Command {
                name,
                rule,
                called,
                program,
                login,
            });
        }

        let command_sites = commands.iter().any(|command| {
            !command.rule.sites.is_empty() || matches!(command.login, Some(Login::Token(_)))
        });
        let network = if policy.internet == Internet::Any
            && policy.local_network
            && policy.open_ports
            && settings.harness.logins.is_empty()
            && !command_sites
        {
            Network::Open
        } else if policy.internet == Internet::Off
            && !policy.local_network
            && !policy.open_ports
            && settings.harness.sites.is_empty()
            && settings.harness.logins.is_empty()
            && !command_sites
        {
            Network::Off
        } else {
            Network::Filtered
        };

        Ok(Self {
            settings,
            private,
            this_program,
            commands,
            network,
            supervision,
            open_files,
        })
    }

    pub fn guard(&self, open: &Open, ports: Ports) -> std::io::Result<Guard> {
        let mut change: Vec<PathBuf> = open.change.iter().cloned().collect();
        if self.settings.policy.graphics_card {
            change.extend(graphics_devices()?);
        }

        Ok(Guard {
            folder: Some(self.settings.folder.clone()),
            name: None,
            stand_ins: (!self.commands.is_empty()).then(|| self.private.of(&Runner::Agent)),
            read: open.read.iter().cloned().collect(),
            change,
            sockets: self.agent_sockets(ports.commands),
            open_files: self.open_files,
            started: self.started().map(Path::to_owned),
            display: self.settings.display.clone(),
            git_certificates: self.git_certificates()?,
        })
    }

    fn git_certificates(&self) -> std::io::Result<Option<GitCertificates>> {
        let files = &self.settings.harness.git_certificates;
        let texts: Vec<String> = files
            .iter()
            .map(fs::read_to_string)
            .collect::<Result<_, _>>()?;

        Ok((!texts.is_empty()).then(|| GitCertificates {
            more: texts.join("\n"),
            all: self.private.tmp.join("git-certificates.pem"),
        }))
    }

    /// Where the guard says that it runs, if anybody waits for that.
    fn started(&self) -> Option<&Path> {
        let is_waited_for = self.settings.policy.files != Files::FolderOnly;

        is_waited_for.then_some(self.private.started.as_path())
    }

    /// Whether any part of the chat may reach some ports and not others.
    pub fn limits_ports(&self) -> bool {
        let has_ports = !self.settings.harness.ports.is_empty() || !self.commands.is_empty();

        match self.network {
            Network::Open => !self.commands.is_empty(),
            Network::Off => has_ports,
            Network::Filtered => true,
        }
    }

    fn is_supervised(&self) -> bool {
        self.supervision != Supervision::ByNono
    }

    /// `commands` is the port where commands with a rule are asked for.
    fn agent_sockets(&self, commands: Option<u16>) -> Rules {
        let policy = &self.settings.policy;
        let mut reachable = Vec::new();
        if policy.containers {
            let folders = self.socket_folders().into_iter().map(Path::to_owned);
            // Its real place is compared, wherever a link leads.
            let sockets = self.sockets().into_iter();
            let sockets = sockets.filter_map(|socket| socket.canonicalize().ok());
            reachable.extend(folders.chain(sockets));
        }

        let unix = match self.supervision {
            Supervision::ByNono if policy.containers => Unix::ByNono,
            Supervision::Own { knows_sockets, .. } if knows_sockets || policy.containers => {
                Unix::Own { reachable }
            }
            _ => Unix::Refused,
        };
        let mut ports: Vec<_> = self
            .settings
            .harness
            .ports
            .iter()
            .copied()
            .map(one)
            .collect();
        if policy.open_ports {
            ports.push(one(0));
            ports.push(OPEN_PORTS);
        }

        let mut connects = ports.clone();
        connects.extend(commands.map(one));
        let tcp = match self.network {
            _ if !self.is_supervised() => Tcp::NotHere,
            Network::Open => Tcp::NotHere,
            Network::Off if connects.is_empty() => Tcp::Refused,
            Network::Off | Network::Filtered => Tcp::ThisMachine {
                connects,
                listens: ports,
            },
        };

        Rules { unix, tcp }
    }

    fn command_sockets(&self, command: &Command<'_>, commands: Option<u16>) -> Rules {
        let agent = match command.login {
            Some(Login::KeyAgent) => Some(key_agent()),
            _ => None,
        };
        let unix = match (agent, self.supervision) {
            (None, _) => Unix::Refused,
            (Some(_), Supervision::ByNono) => Unix::ByNono,
            (Some(agent), Supervision::Own { .. }) => {
                let agent = agent.as_slice().iter();
                Unix::Own {
                    reachable: agent
                        .filter_map(|it| Path::new(it).canonicalize().ok())
                        .collect(),
                }
            }
        };
        let tcp = if self.is_supervised() {
            Tcp::ThisMachine {
                connects: Vec::from_iter(commands.map(one)),
                listens: Vec::new(),
            }
        } else {
            Tcp::NotHere
        };

        Rules { unix, tcp }
    }

    /// Without a supervisor, `nono` looks at the addresses. The kernel lets only one of
    /// both do so.
    fn supervision_in_profile(&self, network: Network) -> Value {
        match self.supervision {
            Supervision::ByNono => json!({ "af_unix_mediation": "pathname" }),
            Supervision::Own { .. } if network == Network::Open => json!({}),
            Supervision::Own {
                kernel_limits_ports: true,
                ..
            } => json!({ "sandbox_policy": "landlock" }),
            // `nono` would not start. Our own check is then the only one.
            Supervision::Own { .. } => json!({ "sandbox_policy": "external" }),
        }
    }

    pub fn needs_filter(&self) -> bool {
        self.network == Network::Filtered || !self.commands.is_empty()
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.commands.iter().map(|command| command.name)
    }

    /// Everybody who may ask for a command. Nobody, if none has a rule.
    pub fn callers(&self) -> Vec<Runner> {
        let agent = (!self.commands.is_empty()).then_some(Runner::Agent);
        let names = self.names().map(str::to_owned);

        agent
            .into_iter()
            .chain(names.map(Runner::Command))
            .collect()
    }

    pub fn offered(&self) -> BTreeMap<String, Offered> {
        let offered = self.commands.iter().map(|command| {
            let logins = self.login_variables();
            let environment = command.rule.environment.iter();
            let offered = Offered {
                run_by: command.rule.run_by.clone(),
                environment: environment
                    .filter(|name| !logins.contains(name.as_str()))
                    .cloned()
                    .collect(),
                folder: self.private.of(&Runner::Command(command.name.to_owned())),
                profile: self.command_profile_path(command),
                start: self.command_start(command),
                is_supervised: self.is_supervised(),
            };

            (command.name.to_owned(), offered)
        });

        offered.collect()
    }

    /// What `nono` runs for a command. The caller's part follows.
    fn command_start(&self, command: &Command<'_>) -> Vec<OsString> {
        let rules = self
            .private
            .of(&Runner::Command(command.name.to_owned()))
            .join(GUARD);
        let mut start: Vec<OsString> = vec![
            self.this_program.clone().into(),
            "guard".into(),
            rules.into(),
            "--".into(),
            command.program.clone().into(),
        ];
        if command.name == "ssh" && !command.rule.sites.is_empty() {
            start.push("-o".into());
            start
                .push(format!("ProxyCommand={} connect %h %p", self.this_program.display()).into());
        }

        start
    }

    fn command_profile_path(&self, command: &Command<'_>) -> PathBuf {
        let name = format!("{}.json", command.name);

        self.private.command_profiles.join(name)
    }

    /// Writes what the sandbox of each command needs.
    pub fn write_commands(&self, ports: Ports) -> std::io::Result<()> {
        for command in &self.commands {
            let open = self.command_open(command);
            let folder = self.private.of(&Runner::Command(command.name.to_owned()));
            let guard = Guard {
                folder: None,
                name: Some(command.called.clone()),
                stand_ins: Some(folder.clone()),
                read: open.read.iter().cloned().collect(),
                change: open.change.iter().cloned().collect(),
                sockets: self.command_sockets(command, ports.commands),
                open_files: self.open_files,
                started: None,
                display: None,
                git_certificates: None,
            };
            fs::write(folder.join(GUARD), serde_json::to_vec(&guard)?)?;
            let profile = self.command_profile(command, &open, ports);
            fs::write(
                self.command_profile_path(command),
                serde_json::to_vec(&profile)?,
            )?;
        }

        Ok(())
    }

    /// What the filter lets through.
    pub fn sites(&self) -> Sites {
        let policy = &self.settings.policy;
        let mut needed = self.agent_sites();
        for command in &self.commands {
            needed.extend(command.rule.sites.iter().cloned());
            if let Some(Login::Token(login)) = command.login {
                needed.extend(host_of(&login.address).map(str::to_owned));
            }
        }

        Sites {
            internet: policy.internet,
            rules: policy.sites.clone(),
            other: policy.other_sites,
            needed,
        }
    }

    /// What the agent program reaches whatever the policy says.
    fn agent_sites(&self) -> BTreeSet<String> {
        let harness = &self.settings.harness;
        let logins = harness.logins.iter();
        let logins = logins.filter_map(|login| host_of(&login.address));

        harness
            .sites
            .iter()
            .cloned()
            .chain(logins.map(str::to_owned))
            .collect()
    }

    pub fn profile(&self, ports: Ports, open: &Open) -> Value {
        let mut files = self.files(open);
        if let Some(changed) = files["allow_file"].as_array_mut() {
            changed.extend(self.started().map(|started| json!(started)));
        }

        if !self.is_supervised() {
            files["unix_socket_subtree_bind"] = json!(self.socket_folders());
            files["unix_socket"] = json!(self.sockets());
        }

        let mut network = self.network(ports);
        let mut profile = json!({
            "meta": { "name": "runtime" },
            "groups": { "include": ["system_read_linux_core"], "exclude": UNWANTED_GROUPS },
            "workdir": { "access": "none" },
            "filesystem": files,
            "environment": self.environment(open),
            "linux": self.supervision_in_profile(self.network),
            "security": { "signal_mode": "isolated", "process_info_mode": "isolated" },
            "allow_gpu": self.settings.policy.graphics_card,
        });
        for (number, login) in self.settings.harness.logins.iter().enumerate() {
            let name = format!("login_{number}");
            self.add_token(&name, &name, login, &mut network, &mut profile);
            if let LoginSource::Command(_) = login.source {
                let capture = &mut profile["credential_capture"][&name];
                capture["timeout_secs"] = json!(AGENT_LOGIN_SECONDS);
                capture["cache_ttl_secs"] = json!(AGENT_LOGIN_KEPT_SECONDS);
            }

            network["tls_intercept"] = json!({ "ca_env_vars": [CODEX_AUTHORITIES] });
        }

        profile["network"] = network;

        profile
    }

    pub fn open(&self) -> Result<Open, Refusal> {
        let policy = &self.settings.policy;
        let harness = &self.settings.harness;
        let mut read: BTreeSet<PathBuf> = harness.read.iter().cloned().collect();
        let mut change: BTreeSet<PathBuf> = harness.change.iter().cloned().collect();
        change.extend(self.temporary_folders());
        read.insert(self.this_program.clone());
        read.insert(self.private.of(&Runner::Agent));
        read.insert(self.private.nono.clone());
        read.extend(system_folders());

        let mut found = Vec::new();
        if policy.files != Files::FolderOnly {
            let mut hidden = self.settings.hidden_folders.clone();
            hidden.push(self.settings.private_folder.clone());
            hidden.extend(login_files(self.settings).map(|(_, file)| file));
            for (folder, program) in program_folders(self.settings, &self.this_program) {
                let holds_hidden = hidden.iter().any(|other| other.starts_with(&folder));
                let own = if holds_hidden { program } else { folder };
                let is_apart = !hidden.iter().any(|other| own.starts_with(other));
                if is_apart && !is_system(&own) {
                    if !own.is_symlink() {
                        read.insert(own.clone());
                    }

                    hidden.push(own);
                }
            }

            let changeable = policy.files == Files::WholeMachine && policy.change_files;
            found = whole_machine(&hidden)?;
            for path in &found {
                if changeable && !is_system(path) {
                    change.insert(path.clone());
                } else {
                    read.insert(path.clone());
                }
            }
        }

        // A folder that is open anyway gets no rule of its own: an agent that can
        // replace it with a link would choose what the rule opens.
        let own = [(&self.settings.folder, &FolderUse::Change)];
        for (folder, folder_use) in own.into_iter().chain(&policy.extra_folders) {
            let is_changed = policy.change_files && *folder_use == FolderUse::Change;
            let is_open = change.iter().any(|open| folder.starts_with(open))
                || (!is_changed && read.iter().any(|open| folder.starts_with(open)));
            if is_open {
                continue;
            }

            let chosen = if is_changed { &mut change } else { &mut read };
            chosen.insert(folder.clone());
        }

        let is_open = |file: &Path| {
            read.iter()
                .chain(&change)
                .any(|open| file.starts_with(open))
        };
        let git = git::Closed::new(self.git(), is_open);
        if git.needs_settings() {
            read.insert(self.private.git.clone());
        }

        Ok(Open {
            read,
            change,
            found,
            git,
        })
    }

    /// The Git that Runtime itself uses, which no agent can replace.
    pub fn git(&self) -> Option<&Path> {
        let mut programs = self.settings.programs.iter();
        programs
            .find(|program| program.ends_with("git"))
            .map(PathBuf::as_path)
    }

    /// What the agent and its commands may change without a rule for it.
    fn temporary_folders(&self) -> BTreeSet<PathBuf> {
        let locks = pnpm_locks().filter(|_| self.settings.policy.change_files);

        locks
            .into_iter()
            .chain([self.private.tmp.clone()])
            .collect()
    }

    fn files(&self, open: &Open) -> Value {
        // `nono` opens what it needs of its own folder itself.
        let mut read = open.read.clone();
        read.remove(&self.private.nono);
        let (read_folders, read_files) = split(read);
        let (change_folders, mut change_files) = split(open.change.clone());
        change_files.extend(WRITABLE_DEVICES.iter().map(PathBuf::from));

        json!({
            "read": read_folders,
            "read_file": read_files,
            "allow": change_folders,
            "allow_file": change_files,
        })
    }

    fn socket_folders(&self) -> Vec<&Path> {
        if !self.settings.policy.containers {
            return Vec::new();
        }

        let mut folders = vec![self.private.tmp.as_path()];
        if self.settings.policy.change_files {
            folders.push(&self.settings.folder);
        }

        folders
    }

    fn sockets(&self) -> Vec<PathBuf> {
        let mut sockets = Vec::from_iter(self.settings.display.clone());
        if self.settings.policy.containers {
            sockets.push(PathBuf::from("/run/docker.sock"));
            sockets.push(PathBuf::from("/run/podman/podman.sock"));
            if let Some(folder) = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
                sockets.push(folder.join("docker.sock"));
                sockets.push(folder.join("podman/podman.sock"));
            }
        }

        sockets.retain(|socket| socket.exists());
        sockets
    }

    fn network(&self, ports: Ports) -> Value {
        let policy = &self.settings.policy;
        let mut network = match self.network {
            Network::Open => return json!({}),
            Network::Off => json!({ "block": true }),
            Network::Filtered => json!({
                "allow_domain": self.open_sites(),
                "deny_domain": self.sites_with(SiteRule::Deny),
                "upstream_proxy": format!("127.0.0.1:{}", ports.sites),
            }),
        };
        let open: Vec<u16> = self
            .settings
            .harness
            .ports
            .iter()
            .copied()
            .chain(ports.commands)
            .collect();
        network["open_port"] = json!(open);
        if policy.open_ports {
            // Port 0 asks for any free one. `nono` only knows it as a listening port.
            network["listen_port"] = json!([0]);
            network["open_port_range"] = json!([OPEN_PORTS]);
        }

        network
    }

    fn sites_with(&self, wanted: SiteRule) -> Vec<&str> {
        let policy = &self.settings.policy;
        if policy.internet != Internet::Listed {
            return Vec::new();
        }

        policy
            .sites
            .iter()
            .filter(|(_, rule)| **rule == wanted)
            .map(|(site, _)| site.as_str())
            .collect()
    }

    /// The sites `nono` passes on to the filter. When the filter has to decide
    /// about unlisted ones, that is all of them.
    fn open_sites(&self) -> Vec<Value> {
        let policy = &self.settings.policy;
        let filter_decides = policy.local_network
            || policy.internet == Internet::Any
            || (policy.internet == Internet::Listed && policy.other_sites == OtherSites::Ask);
        let mut sites: Vec<Value> = if filter_decides {
            vec![json!("*")]
        } else {
            let allowed = self.sites_with(SiteRule::Allow).into_iter();
            let agent = self.agent_sites().into_iter().map(Value::from);

            agent.chain(allowed.map(Value::from)).collect()
        };
        let reading =
            ["GET", "HEAD", "OPTIONS"].map(|method| json!({ "method": method, "path": "/**" }));
        for site in self.sites_with(SiteRule::ReadOnly) {
            sites.push(json!({ "domain": site, "endpoints": reading }));
        }

        if sites.is_empty() {
            sites.push(json!(NO_SITE));
        }

        sites
    }

    fn environment(&self, open: &Open) -> Value {
        let given = format!("{}*", given::PREFIX);
        let mut names: BTreeSet<&str> = BASIC_ENVIRONMENT.into();
        names.insert(&given);
        names.extend(self.settings.harness.environment.iter().map(String::as_str));
        match &self.settings.policy.environment {
            Environment::Basic => {}
            Environment::Chosen(chosen) => names.extend(chosen.iter().map(String::as_str)),
            Environment::All => {
                names.insert("*");
            }
        }

        let mut environment = self.environment_of(&names);
        environment["deny_vars"] = json!(self.login_variables());
        if open.git.needs_settings() {
            environment["set_vars"]["GIT_CONFIG_GLOBAL"] = json!(self.private.git);
        }

        for (name, value) in open.git.variables() {
            environment["set_vars"][name] = json!(value);
        }

        environment
    }

    /// The variables that hold a login.
    fn login_variables(&self) -> BTreeSet<&str> {
        token_logins(self.settings)
            .filter_map(|(_, login)| match &login.source {
                LoginSource::Variable(name) => Some(name.as_str()),
                _ => None,
            })
            .collect()
    }

    fn environment_of(&self, names: &BTreeSet<&str>) -> Value {
        let logins = self.login_variables();
        let names: BTreeSet<&str> = names.difference(&logins).copied().collect();
        let mut set = Map::new();
        set.insert("TMPDIR".to_owned(), json!(self.private.tmp));
        let for_zsh = self.private.tmp.join("zsh");
        set.insert("TMPPREFIX".to_owned(), json!(for_zsh));
        let given_back = ["HOME", RUNTIME_FOLDER_VARIABLE];
        for name in FOLDER_VARIABLES.into_iter().chain(given_back) {
            if let Ok(value) = env::var(name)
                && (names.contains("*") || names.contains(name))
            {
                set.insert(name.to_owned(), json!(value));
            }
        }

        json!({
            "allow_vars": names,
            "set_vars": set,
        })
    }

    fn command_open(&self, command: &Command<'_>) -> Open {
        let rule = command.rule;
        let mut read = system_folders();
        read.extend([
            self.this_program.clone(),
            self.private.nono.clone(),
            self.private.of(&Runner::Command(command.name.to_owned())),
            command.program.clone(),
        ]);
        read.extend(helper_folder(&command.program).map(Path::to_owned));
        let mut change = self.temporary_folders();
        let chat_folder = rule.chat_folder.map(|used| (&self.settings.folder, used));
        let folders = rule.folders.iter().map(|(path, used)| (path, *used));
        for (path, used) in folders.chain(chat_folder) {
            match used {
                FolderUse::Change if self.settings.policy.change_files => {
                    change.insert(path.clone())
                }
                _ => read.insert(path.clone()),
            };
        }

        Open {
            read,
            change,
            found: Vec::new(),
            git: git::Closed::default(),
        }
    }

    fn command_profile(&self, command: &Command<'_>, open: &Open, ports: Ports) -> Value {
        let rule = command.rule;
        let names = rule.environment.iter().map(String::as_str);
        let mut names: BTreeSet<&str> = BASIC_ENVIRONMENT.into_iter().chain(names).collect();
        if matches!(command.login, Some(Login::KeyAgent)) {
            names.insert("SSH_AUTH_SOCK");
        }

        let mut environment = self.environment_of(&names);
        environment["deny_vars"] = json!(self.login_variables());
        if command.name == "ssh" {
            environment["set_vars"]["SHELL"] = json!("/bin/sh");
        }

        let mut sites: BTreeSet<&str> = rule.sites.iter().map(String::as_str).collect();
        if let Some(Login::Token(login)) = command.login {
            sites.extend(host_of(&login.address));
        }

        let mut network = if sites.is_empty() {
            json!({ "block": true })
        } else {
            json!({
                "allow_domain": sites,
                "upstream_proxy": format!("127.0.0.1:{}", ports.sites),
            })
        };
        network["open_port"] = json!(ports.commands.as_slice());
        let mut profile = json!({
            "meta": { "name": "runtime" },
            "groups": { "include": ["system_read_linux_core"], "exclude": UNWANTED_GROUPS },
            "workdir": { "access": "none" },
            "filesystem": self.files(open),
            "linux": self.supervision_in_profile(Network::Filtered),
            "security": { "signal_mode": "isolated", "process_info_mode": "isolated" },
        });
        match command.login {
            Some(Login::Token(login)) => {
                self.add_token(command.name, "login", login, &mut network, &mut profile);
            }
            Some(Login::KeyAgent) if !self.is_supervised() => {
                profile["filesystem"]["unix_socket"] = json!(key_agent().as_slice());
            }
            Some(Login::KeyAgent) | None => {}
        }

        profile["network"] = network;
        profile["environment"] = environment;

        profile
    }

    /// The program sees a placeholder, and `nono` puts the token in its requests.
    /// `capture` names the program that prints the token, if one does.
    fn add_token(
        &self,
        name: &str,
        capture: &str,
        login: &TokenLogin,
        network: &mut Value,
        profile: &mut Value,
    ) {
        let source = match &login.source {
            LoginSource::File(path) => format!("file://{}", path.display()),
            LoginSource::Variable(name) => format!("env://{name}"),
            LoginSource::Command(line) => {
                // The command finds its own login in the person's home, not in nono's.
                // `nono` follows links to the program that it starts, and programs such as
                // those of coreutils go by the name of the link.
                let this_program = self.this_program.display().to_string();
                let mut arguments = vec![this_program, "read-login".to_owned()];
                let given_back = ["HOME", "TMPDIR", RUNTIME_FOLDER_VARIABLE];
                for name in FOLDER_VARIABLES.into_iter().chain(given_back) {
                    if let Ok(value) = env::var(name) {
                        arguments.push(format!("--set={name}={value}"));
                    }
                }

                arguments.push("--".to_owned());
                arguments.extend(line.iter().cloned());
                profile["credential_capture"][capture] =
                    json!({ "command": arguments, "timeout_secs": 30 });
                format!("cmd://{capture}")
            }
        };
        network["custom_credentials"][name] = json!({
            "upstream": login.address,
            "credential_key": source,
            "env_var": login.variable,
            "inject_header": login.header,
            "credential_format": login.format,
            "endpoint_policy": request_rules(login),
        });
        let routes = network["custom_credentials"].as_object();
        network["credentials"] = json!(routes.map(|routes| routes.keys().collect::<Vec<_>>()));
        network["approval_backends"] = json!({ APPROVALS: {
            "type": "webhook",
            "url": format!("unix://{}", self.private.login_questions.display()),
            "timeout_secs": APPROVAL_SECONDS,
        } });
        network["approval_defaults"] =
            json!({ "backend": APPROVALS, "timeout_secs": APPROVAL_SECONDS });
    }
}

fn system_folders() -> BTreeSet<PathBuf> {
    SYSTEM_FOLDERS
        .iter()
        .chain(&NIX_FOLDERS)
        .map(PathBuf::from)
        .filter(|folder| folder.exists())
        .collect()
}

/// The program a rule is about, before and after following links, or `None` if it
/// is not on this machine.
fn program_of(name: &str, rule: &CommandRule) -> Result<Option<(PathBuf, PathBuf)>, Refusal> {
    let Some(program) = rule.program.clone().or_else(|| on_path(name)) else {
        return Ok(None);
    };

    match program.canonicalize() {
        Ok(real) => Ok(Some((program, real))),
        Err(error) => Err(refuse(
            format!("commands.{name}.program"),
            format!("{}: {error}", program.display()),
        )),
    }
}

/// Helpers live beside a program that is outside the usual folders.
fn helper_folder(program: &Path) -> Option<&Path> {
    program.parent().filter(|folder| !is_on_path(folder))
}

/// The programs that Runtime runs outside the sandbox, each after its folder. Every
/// link to one counts too, because it decides which program starts. A link to a
/// folder stands for itself.
fn program_folders(settings: &Settings, this_program: &Path) -> Vec<(PathBuf, PathBuf)> {
    let programs = settings.programs.iter().map(PathBuf::as_path);

    programs
        .chain([this_program, settings.nono.as_path()])
        .chain(settings.bubblewrap.as_deref())
        .flat_map(steps_to)
        .filter_map(|step| {
            let folder = if step.is_dir() {
                step.as_path()
            } else {
                step.parent()?
            };

            Some((folder.to_owned(), step))
        })
        .collect()
}

fn check(settings: &Settings, this_program: &Path) -> Result<(), Refusal> {
    let policy = &settings.policy;
    for name in policy.commands.keys() {
        if name.contains('/') || name.starts_with('.') || name.is_empty() {
            let reason = "a command is named without its folder";
            return Err(refuse(format!("commands.{name}"), reason));
        }
    }

    if let Some(name) = given::replaces_own(settings) {
        return Err(Refusal::Variable(name));
    }

    let programs = program_folders(settings, this_program);
    let changed = policy
        .extra_folders
        .iter()
        .chain(policy.commands.values().flat_map(|rule| &rule.folders))
        .filter(|(_, used)| **used == FolderUse::Change)
        .map(|(folder, _)| folder);
    let changed = changed
        .chain([&settings.folder])
        .filter(|_| policy.change_files);
    for folder in changed.chain(&settings.harness.change) {
        let folder = folder.canonicalize().unwrap_or_else(|_| folder.clone());
        let holds_program = |(place, _): &(PathBuf, PathBuf)| place.starts_with(&folder);
        if programs.iter().any(holds_program) {
            let reason = format!("{} holds Runtime's own programs", folder.display());
            return Err(refuse("change_files", reason));
        }
    }

    let listed = policy.sites.keys().map(|site| ("sites".to_owned(), site));
    let harness = settings.harness.sites.iter();
    let harness = harness.map(|site| ("harness sites".to_owned(), site));
    let commands = policy.commands.iter().flat_map(|(name, rule)| {
        rule.sites
            .iter()
            .map(move |site| (format!("commands.{name}.sites"), site))
    });
    for (rule, site) in listed.chain(harness).chain(commands) {
        if !is_valid(site) {
            return Err(refuse(
                rule,
                format!("\"{site}\" is not a site. Write it as example.com or *.example.com"),
            ));
        }
    }

    let mut helpers = Vec::new();
    for (name, rule) in &policy.commands {
        let program = program_of(name, rule)?;
        if let Some(folder) = program.as_ref().and_then(|(_, real)| helper_folder(real)) {
            helpers.push((format!("commands.{name}.program"), folder.to_owned()));
        }
    }

    let hidden = settings
        .hidden_folders
        .iter()
        .chain([&settings.private_folder, &settings.approvals]);
    let given = policy
        .extra_folders
        .keys()
        .map(|folder| ("extra_folders".to_owned(), folder))
        .chain(policy.commands.iter().flat_map(|(name, rule)| {
            let folders = rule.folders.keys();
            folders.map(move |folder| (format!("commands.{name}.folders"), folder))
        }))
        .chain(helpers.iter().map(|(rule, folder)| (rule.clone(), folder)));
    for (rule, folder) in given {
        if !folder.is_absolute() {
            let reason = format!("{} is not a full path", folder.display());
            return Err(refuse(rule, reason));
        }

        let given = folder;
        let folder = given.canonicalize().unwrap_or_else(|_| given.clone());
        if folder != *given {
            let reason = format!(
                "{} leads to {}. Name that",
                given.display(),
                folder.display()
            );
            return Err(refuse(rule, reason));
        }

        let overlap = hidden
            .clone()
            .find(|other| other.starts_with(&folder) || folder.starts_with(other));
        if let Some(other) = overlap {
            return Err(refuse(
                rule,
                format!(
                    "{} overlaps {}, which belongs to Runtime",
                    folder.display(),
                    other.display()
                ),
            ));
        }
    }

    if let Some(display) = &settings.display {
        let full = |path: &PathBuf| path.canonicalize().unwrap_or_else(|_| path.clone());
        let place = full(display);
        let mut changed = settings.harness.change.iter().chain([&settings.folder]);
        let mut closed = settings.hidden_folders.iter();
        if !closed.any(|folder| place.starts_with(full(folder)))
            || changed.any(|folder| place.starts_with(full(folder)))
        {
            let reason = format!(
                "{} is not in a hidden folder that is closed to the agent, which could replace it",
                display.display()
            );
            return Err(refuse("display", reason));
        }
    }

    let harness = settings.harness.read.iter().chain(&settings.harness.change);
    let shown = harness.map(|folder| ("harness", folder));
    for (rule, folder) in shown.chain([("folder", &settings.folder)]) {
        let folder = folder.canonicalize().unwrap_or_else(|_| folder.clone());
        if folder.starts_with(&settings.private_folder) {
            let reason = format!("{} is in the private folder", folder.display());
            return Err(refuse(rule, reason));
        }

        let hidden = hidden.clone().find(|hidden| hidden.starts_with(&folder));
        if let Some(hidden) = hidden {
            return Err(refuse(
                rule,
                format!("{} holds {}", folder.display(), hidden.display()),
            ));
        }
    }

    let commands = policy.commands.values();
    let system = SYSTEM_FOLDERS.iter().chain(&NIX_FOLDERS).map(PathBuf::from);
    let readable: Vec<PathBuf> = [&settings.folder]
        .into_iter()
        .chain(&settings.harness.read)
        .chain(&settings.harness.change)
        .chain(policy.extra_folders.keys())
        .chain(commands.flat_map(|rule| rule.folders.keys()))
        .chain(helpers.iter().map(|(_, folder)| folder))
        .cloned()
        .chain(system)
        .map(|folder| folder.canonicalize().unwrap_or(folder))
        .collect();
    for (name, login) in token_logins(settings) {
        if let LoginSource::File(file) = &login.source
            && (!file.is_absolute() || file.components().any(|part| part == Component::ParentDir))
        {
            let reason = format!("{} is not a full path", file.display());
            return Err(refuse(format!("commands.{name}.login"), reason));
        }
    }

    for (name, file) in login_files(settings) {
        if let Some(folder) = readable.iter().find(|folder| file.starts_with(folder)) {
            return Err(refuse(
                format!("commands.{name}.login"),
                format!(
                    "{} is in {}, which this chat may read",
                    file.display(),
                    folder.display()
                ),
            ));
        }
    }

    let chosen = match &policy.environment {
        Environment::Chosen(chosen) => Some(("environment".to_owned(), chosen)),
        _ => None,
    };
    let of_commands = policy.commands.iter();
    let of_commands =
        of_commands.map(|(name, rule)| (format!("commands.{name}.environment"), &rule.environment));
    for (rule, names) in of_commands.chain(chosen) {
        if let Some(pattern) = names.iter().find(|name| name.contains('*')) {
            let reason = format!("\"{pattern}\" is a pattern. Write each name in full");
            return Err(refuse(rule, reason));
        }
    }

    for (name, rule) in &policy.commands {
        if let Some(Login::Token(login)) = &rule.login
            && !host_of(&login.address)
                .is_some_and(|host| is_valid(host) && host.parse::<IpAddr>().is_err())
        {
            return Err(refuse(
                format!("commands.{name}.login.address"),
                format!("\"{}\" is not an https address with a name", login.address),
            ));
        }

        for runner in &rule.run_by {
            if let Runner::Command(caller) = runner
                && !policy.commands.contains_key(caller)
            {
                return Err(refuse(
                    format!("commands.{name}.run_by"),
                    format!("\"{caller}\" has no rule of its own"),
                ));
            }
        }
    }

    Ok(())
}

fn token_logins(settings: &Settings) -> impl Iterator<Item = (&str, &TokenLogin)> {
    let commands = settings.policy.commands.iter();

    commands.filter_map(|(name, rule)| match &rule.login {
        Some(Login::Token(login)) => Some((name.as_str(), login)),
        _ => None,
    })
}

/// `file` without links, also if it or the folders it belongs in do not exist yet.
fn resolved(file: &Path) -> PathBuf {
    match file.canonicalize() {
        Ok(file) => return file,
        Err(error) if error.kind() != ErrorKind::NotFound => return file.to_owned(),
        Err(_) => {}
    }

    let (Some(folder), Some(name)) = (file.parent(), file.file_name()) else {
        return file.to_owned();
    };

    match file.read_link() {
        Ok(target) => resolved(&folder.join(target)),
        Err(_) => resolved(folder).join(name),
    }
}

/// The files that hold a login, with the command that uses each.
fn login_files(settings: &Settings) -> impl Iterator<Item = (String, PathBuf)> {
    token_logins(settings).filter_map(|(name, login)| match &login.source {
        LoginSource::File(file) => Some((name.to_owned(), resolved(file))),
        _ => None,
    })
}

fn host_of(address: &str) -> Option<&str> {
    let rest = address.strip_prefix("https://")?;
    let authority = rest.split('/').next()?;

    authority.split(':').next()
}

fn split(paths: BTreeSet<PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    paths
        .into_iter()
        .filter(|path| path.exists())
        .partition(|path| path.is_dir())
}

fn request_rules(login: &TokenLogin) -> Value {
    let with = |wanted: Rule| -> Vec<Value> {
        login
            .requests
            .iter()
            .filter(|request| request.rule == wanted)
            .map(|request| json!({ "method": request.method, "path": request.path }))
            .collect()
    };
    let default = match login.other_requests {
        Rule::Allow => "allow",
        Rule::Ask => "approve",
        Rule::Deny => "deny",
    };

    json!({
        "default": { "decision": default },
        "deny": with(Rule::Deny),
        "approve": with(Rule::Ask),
        "allow": with(Rule::Allow),
    })
}
