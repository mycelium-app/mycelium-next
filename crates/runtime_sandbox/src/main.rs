//! Runs an agent's command inside a sandbox that enforces a policy.

mod address;
mod again;
mod attend;
mod commands;
mod connect;
mod control_group;
#[cfg(target_os = "linux")]
mod desktop;
mod files;
mod filter;
mod git;
mod given;
mod guard;
mod login;
mod machine;
mod namespace;
mod nono;
mod profile;
mod question;
mod settings;
mod sites;
mod sockets;
mod stand_in;
mod start;

use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::DirBuilderExt,
        process::{CommandExt, ExitStatusExt},
    },
    path::{self, Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::Arc,
};

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use rustix::process::{Resource, Rlimit, Signal, getpid, getrlimit, kill_process, setrlimit};
use serde::Serialize;

use crate::{
    commands::{Commands, code},
    files::{has_nvidia, second_places},
    filter::{FilterSettings, Ports},
    guard::Guard,
    nono::Nono,
    profile::{GUARD, PrivateFolders, Supervision, Translator},
    settings::{Files, Runner, Settings},
    sockets::supervisor::Supervisor,
    stand_in::Access,
    start::{Start, end_with},
};

const NONO_VERSION: &str = "nono 0.84.0";

#[derive(Parser)]
struct Arguments {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    #[cfg(target_os = "linux")]
    /// Run a chat's desktop until the input is closed.
    #[command(hide = true)]
    DesktopService { sway: PathBuf, wayvnc: PathBuf },
    /// Run a command under the policy in a settings file.
    Run {
        settings: PathBuf,
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    #[command(hide = true)]
    RunOnce {
        settings: PathBuf,
        #[arg(long)]
        parent: u32,
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    #[command(hide = true)]
    EndBy { signal: i32 },
    #[command(hide = true)]
    Filter,
    #[command(hide = true)]
    Connect { host: String, port: u16 },
    #[command(hide = true)]
    Guard {
        rules: PathBuf,
        #[arg(long)]
        call: Option<PathBuf>,
        #[arg(long)]
        supervisor: Option<PathBuf>,
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    #[command(hide = true)]
    SocketHelper { rules: String },
    #[command(hide = true)]
    Command { start: String },
    #[command(hide = true)]
    StandIn {
        folder: PathBuf,
        command: String,
        #[arg(last = true)]
        arguments: Vec<OsString>,
    },
    #[command(hide = true)]
    ReadLogin {
        #[arg(long = "set")]
        variables: Vec<String>,
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    /// Says whether the login on stdin can be read now. If not, prints what to do.
    CheckLogin,
    /// Prints as JSON what this machine cannot enforce, and why.
    CheckMachine {
        #[arg(long)]
        nono: PathBuf,
        #[arg(long)]
        bubblewrap: Option<PathBuf>,
    },
}

fn main() -> anyhow::Result<()> {
    match Arguments::parse().action {
        #[cfg(target_os = "linux")]
        Action::DesktopService { sway, wayvnc } => desktop::serve(&sway, &wayvnc),
        Action::Run { settings, command } => run(&settings, &command),
        Action::RunOnce {
            settings,
            parent,
            command,
        } => {
            if !end_with(parent, Signal::KILL)? {
                bail!("the chat ended before its sandbox started");
            }

            become_nono(read_settings(&settings)?, &command)
        }
        Action::EndBy { signal } => {
            if let Some(signal) = Signal::from_named_raw(signal) {
                kill_process(getpid(), signal)?;
            }

            std::process::exit(128 + signal)
        }
        Action::Filter => filter::run(serde_json::from_reader(io::stdin())?),
        Action::Connect { host, port } => connect::run(&host, port),
        Action::Guard {
            rules,
            call,
            supervisor,
            command,
        } => {
            let guard: Guard = serde_json::from_slice(&fs::read(rules)?)?;
            guard.run(call.as_deref(), supervisor.as_deref(), &command)
        }
        Action::SocketHelper { rules } => sockets::helper::run(serde_json::from_str(&rules)?),
        Action::Command { start } => serde_json::from_str::<Start>(&start)?.run(),
        Action::StandIn {
            folder,
            command,
            arguments,
        } => stand_in::run(&folder, command, arguments),
        Action::ReadLogin { variables, command } => {
            let variables = variables
                .iter()
                .filter_map(|variable| variable.split_once('='));
            let mut program = Command::new(&command[0]);
            given::keep_from(&mut program);
            let program = program.args(&command[1..]).env_remove("TMPDIR");
            let program = program.envs(variables);
            let error = program.current_dir("/").exec();

            Err(error).with_context(|| format!("cannot start {}", command[0].display()))
        }
        Action::CheckLogin => check_login(),
        Action::CheckMachine { nono, bubblewrap } => {
            let refused = machine::check(&nono, bubblewrap.as_deref())?;
            println!("{}", serde_json::to_string(&refused)?);

            Ok(())
        }
    }
}

fn run(path: &Path, command: &[OsString]) -> anyhow::Result<()> {
    if !cfg!(target_os = "linux") {
        bail!("policies are only supported on Linux");
    }

    let path = &path::absolute(path)?;
    leave_the_callers_folder()?;
    let settings = read_settings(path)?;
    if settings.policy.files == Files::FolderOnly {
        return become_nono(settings, command);
    }

    let mut start = Command::new(env::current_exe()?);
    start
        .args(["run-once", "--parent", &std::process::id().to_string()])
        .arg(path)
        .arg("--")
        .args(command);
    let private = PrivateFolders::new(&settings.private_folder);

    end_like(again::run(&private, start)?)
}

fn end_like(status: ExitStatus) -> anyhow::Result<()> {
    if let Some(signal) = status.signal() {
        // Only a program that catches no signals can end by any of them.
        let error = Command::new(env::current_exe()?)
            .args(["end-by", &signal.to_string()])
            .exec();

        return Err(error.into());
    }

    std::process::exit(code(status))
}

/// An agent can put a file there that a program loads by itself, such as one that prints
/// a login outside the sandbox.
fn leave_the_callers_folder() -> io::Result<()> {
    env::set_current_dir("/")
}

fn read_settings(path: &Path) -> anyhow::Result<Settings> {
    let text = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;

    serde_json::from_slice(&text)
        .context("this machine does not understand the policy, so the agent was not started")
}

/// Whoever started this program then holds the agent's own input, output, signals and
/// exit code.
fn become_nono(mut settings: Settings, command: &[OsString]) -> anyhow::Result<()> {
    check_version(&settings.nono)?;
    make_private(&settings.private_folder)?;
    settings.private_folder = settings.private_folder.canonicalize()?;
    let folder = settings
        .folder
        .canonicalize()
        .with_context(|| format!("cannot open {}", settings.folder.display()))?;
    if folder != settings.folder {
        bail!(
            "{} leads to {}. Start the chat there",
            settings.folder.display(),
            folder.display()
        );
    }

    let named = settings.hidden_folders.clone();
    for hidden in &mut settings.hidden_folders {
        *hidden = hidden.canonicalize().unwrap_or_else(|_| hidden.clone());
    }

    let harness = &mut settings.harness;
    for path in harness.read.iter_mut().chain(&mut harness.change) {
        let Ok(real) = path.canonicalize() else {
            continue;
        };
        let was_hidden = named.iter().any(|hidden| path.starts_with(hidden));
        let mut hidden = settings.hidden_folders.iter();
        if !was_hidden && hidden.any(|hidden| real.starts_with(hidden) && *path != real) {
            bail!("{} leads to Runtime's own data", path.display());
        }

        *path = real;
    }

    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    let hidden = settings.hidden_folders.iter();
    let hidden: Vec<&PathBuf> = hidden.chain([&settings.private_folder]).collect();
    let mounted_again = second_places(&hidden, &mounts);
    if mounted_again.iter().any(|place| folder.starts_with(place)) {
        bail!(
            "{} is part of Runtime's own data, which is mounted twice. Choose another folder",
            folder.display()
        );
    }

    settings.hidden_folders.extend(mounted_again);

    let private = PrivateFolders::new(&settings.private_folder);
    // Stand-ins of rules that are gone would hide the ordinary programs.
    for stand_ins in [&private.of(&Runner::Agent), &private.commands] {
        match fs::remove_dir_all(stand_ins) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }

    make_private(&private.nono)?;
    make_private(&private.tmp)?;
    make_private(&private.of(&Runner::Agent))?;
    let open_files = allow_more_open_files().context("cannot raise the limit of open files")?;
    let is_watched_by_nono = settings.policy.graphics_card && has_nvidia()?;
    if is_watched_by_nono {
        eprintln!(
            "runtime_sandbox: with the graphics card of this machine, a chat gets only a weaker check of its connections, and no Unix sockets"
        );
    }

    let supervisor = (!is_watched_by_nono && sockets::can_be_supervised())
        .then(|| Supervisor::new(&private.supervisor))
        .transpose()?;
    let supervision = match &supervisor {
        Some(supervisor) => Supervision::Own {
            knows_sockets: supervisor.knows_sockets(),
            kernel_limits_ports: sockets::kernel_limits_ports(),
        },
        None => Supervision::ByNono,
    };
    let this_program = env::current_exe()?;
    let translator = Translator::new(&settings, &private, this_program, supervision, open_files)?;
    // `nono` could only look at an address that the program can still change.
    if supervisor.is_none() && !sockets::kernel_limits_ports() && translator.limits_ports() {
        let reason = machine::no_connections(is_watched_by_nono, sockets::may_look_into_children());
        bail!(reason);
    }

    let nono = Nono::new(&settings, &private);
    let ports = if translator.needs_filter() {
        start_filter(&settings, &private, &translator, &nono)?
    } else {
        Ports::default()
    };
    let open = translator.open()?;
    write_json(&private.found, &open.found)?;
    fs::write(&private.started, "")?;
    if open.read.contains(&private.git) {
        let mut programs = settings.programs.iter();
        let git = programs.find(|program| program.ends_with("git"));
        git::write_identity(git.map(PathBuf::as_path), &private.git)
            .context("cannot write Git's settings")?;
    }

    let rules = private.of(&Runner::Agent).join(GUARD);
    write_json(&rules, &translator.guard(&open, ports)?)?;
    write_json(&private.profile, &translator.profile(ports, &open))?;

    let this_program = env::current_exe()?;
    let mut nono = nono.command(&private.profile);
    nono.current_dir(&settings.folder)
        .arg(&this_program)
        .arg("guard")
        .arg(rules);
    if supervisor.is_some() {
        nono.arg("--supervisor").arg(&private.supervisor);
    }

    nono.arg("--").args(command);
    let is_supervised = supervisor.is_some();
    if let Some(supervisor) = supervisor {
        supervisor.start()?;
    }

    if let Some(bubblewrap) = &settings.bubblewrap {
        let around =
            namespace::around(bubblewrap, &settings, &private, &open, &this_program, &nono)?;
        let status = namespace::run(around)
            .with_context(|| format!("cannot start {}", bubblewrap.display()))?;
        std::process::exit(code(status));
    }

    if is_supervised {
        let status = attend::attend(nono)
            .with_context(|| format!("cannot start {}", settings.nono.display()))?;

        return end_like(status);
    }

    let error = nono.exec();

    Err(error).with_context(|| format!("cannot start {}", settings.nono.display()))
}

/// `nono` opens everything that a chat may use at once, which can be more than a program
/// may usually open. Returns the limit before, which the guard gives to the agent: some
/// programs cannot work with a high one.
fn allow_more_open_files() -> rustix::io::Result<Option<u64>> {
    let Rlimit { current, maximum } = getrlimit(Resource::Nofile);
    let raised = Rlimit {
        current: maximum,
        maximum,
    };
    setrlimit(Resource::Nofile, raised)?;

    Ok(current)
}

fn check_login() -> anyhow::Result<()> {
    leave_the_callers_folder()?;
    let login = serde_json::from_reader(io::stdin());
    // The cause could repeat a token that is in the wrong place.
    let Ok(login) = login else {
        bail!("this is not a login");
    };
    if let Err(reason) = login::check(&login) {
        println!("{reason}");
        std::process::exit(1);
    }

    Ok(())
}

fn check_version(nono: &Path) -> anyhow::Result<()> {
    let mut program = Command::new(nono);
    given::keep_from(&mut program);
    let output = program
        .arg("--version")
        .output()
        .with_context(|| format!("cannot start {}", nono.display()))?;
    let version = String::from_utf8_lossy(&output.stdout);
    if version.trim() != NONO_VERSION {
        bail!(
            "the policy needs {NONO_VERSION}, but {} is \"{}\"",
            nono.display(),
            version.trim()
        );
    }

    Ok(())
}

fn make_private(folder: &Path) -> anyhow::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .with_context(|| format!("cannot make {}", folder.display()))
}

fn start_filter(
    settings: &Settings,
    private: &PrivateFolders,
    translator: &Translator<'_>,
    nono: &Nono,
) -> anyhow::Result<Ports> {
    match fs::remove_file(&private.login_questions) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }

    let mut callers = BTreeMap::new();
    for caller in translator.callers() {
        callers.insert(token()?, caller);
    }

    let mut filter = Command::new(env::current_exe()?);
    given::keep_from(&mut filter);
    let mut filter = filter
        .arg("filter")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let filter_settings = FilterSettings {
        sites: translator.sites(),
        local_network: settings.policy.local_network,
        approvals: settings.approvals.clone(),
        login_questions: private.login_questions.clone(),
        commands: (!callers.is_empty()).then(|| Commands {
            nono: nono.clone(),
            callers: callers.clone(),
            rules: translator.offered(),
            running: Arc::default(),
        }),
        parent: std::process::id(),
    };
    let mut input = filter.stdin.take().context("the filter has no input")?;
    input.write_all(&serde_json::to_vec(&filter_settings)?)?;
    drop(input);
    let output = filter.stdout.take().context("the filter has no output")?;
    let mut line = String::new();
    BufReader::new(output).read_line(&mut line)?;
    let ports: Ports =
        serde_json::from_str(&line).context("the sandbox's network filter did not start")?;
    let Some(port) = ports.commands else {
        return Ok(ports);
    };

    make_private(&private.command_profiles)?;
    for (token, caller) in callers {
        let folder = private.of(&caller);
        make_private(&folder)?;
        let access = Access {
            port,
            token,
            server: filter.id().cast_signed(),
        };
        stand_in::write(&folder, &access, &env::current_exe()?, translator.names())?;
    }

    translator.write_commands(ports)?;

    Ok(ports)
}

fn write_json(path: &Path, value: &impl Serialize) -> anyhow::Result<()> {
    Ok(fs::write(path, serde_json::to_vec_pretty(value)?)?)
}

/// Shows which caller a request comes from.
fn token() -> anyhow::Result<String> {
    let mut bytes = [0; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;

    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
