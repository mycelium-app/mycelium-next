use std::{
    env, io,
    path::{self, Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use runtime_harness::harness::Harness;
use runtime_protocol::{id::HarnessId, release_version};
use runtime_server::{
    apps::{self, Installed},
    backup::find_restic,
    chats::Chats,
    copies::git_program,
    folders::{FolderArguments, Folders},
    join::join,
    logins::{LOGIN_TOKEN, print_login_token},
    network::Network,
    proxy::Proxy,
    sandbox::{
        RUN_FOR_APP, SEND_COPY, Sandbox, TAKE_COPY, find_bubblewrap, find_nono, find_own_version,
        run_for_app, send_wanted_copy, take_wanted_copy,
    },
    setup::{DesktopApps, Setup},
    socket::Socket,
};
use runtime_update::{FETCH_TOOLS, FINISH_UPDATE, Installation, RELEASES};
use tokio::signal::unix::{SignalKind, signal};

const VERSION: &str = release_version!();

/// Runs agents on this machine and keeps their chats.
#[derive(Parser)]
#[command(version = VERSION)]
struct Arguments {
    #[command(subcommand)]
    action: Option<Action>,

    #[command(flatten)]
    folders: FolderArguments,

    /// The agent for chats whose app does not choose one
    #[arg(
        long,
        env = "MYCELIUM_RUNTIME_DEFAULT_HARNESS",
        default_value = "claude"
    )]
    default_harness: String,

    /// The runtime_keeper program [default: beside this program]
    #[arg(long, env = "MYCELIUM_RUNTIME_KEEPER")]
    keeper: Option<PathBuf>,

    /// The runtime_proxy program, for agents that use an API key [default: beside this program]
    #[arg(long, env = "MYCELIUM_RUNTIME_PROXY")]
    proxy: Option<PathBuf>,

    /// The runtime_sandbox program, which enforces policies [default: beside this program]
    #[arg(long, env = "MYCELIUM_RUNTIME_SANDBOX")]
    sandbox: Option<PathBuf>,

    /// The nono program, which runtime_sandbox uses [default: in PATH]
    #[arg(long, env = "MYCELIUM_RUNTIME_NONO")]
    nono: Option<PathBuf>,

    /// The bwrap program, which hides the programs of this machine from agents with a policy [default: in PATH]
    #[arg(long, env = "MYCELIUM_RUNTIME_BUBBLEWRAP")]
    bubblewrap: Option<PathBuf>,

    /// The runtime_mcp program, for the MCP servers of chats [default: beside this program]
    #[arg(long, env = "MYCELIUM_RUNTIME_MCP")]
    mcp: Option<PathBuf>,

    /// The folder that describes the installed apps [default: share/mycelium-runtime/apps beside the folder of this program]
    #[arg(long, env = "MYCELIUM_RUNTIME_APPS")]
    apps: Option<PathBuf>,

    /// The folder of the programs that open the windows of apps [default: the folder of this program]
    #[arg(long, env = "MYCELIUM_RUNTIME_APP_PROGRAMS")]
    app_programs: Option<PathBuf>,

    /// The restic program, for backups [default: in PATH]
    #[arg(long, env = "MYCELIUM_RUNTIME_RESTIC")]
    restic: Option<PathBuf>,

    /// Never reach other machines through the public relays of iroh's makers
    #[arg(long, env = "MYCELIUM_RUNTIME_NO_PUBLIC_RELAYS")]
    no_public_relays: bool,

    /// Where new versions of Mycelium Runtime are published
    #[arg(long, env = "MYCELIUM_RUNTIME_RELEASES", default_value = RELEASES)]
    releases: String,
}

#[derive(Subcommand)]
enum Action {
    /// Joins the running server to a network, on a machine without a screen
    ///
    /// It reads the code that another machine's invitation shows from its input,
    /// because other people on this machine can see arguments.
    Join,
}

#[tokio::main]
async fn main() -> Result<()> {
    let action = env::args_os().nth(1);
    if action.as_ref().is_some_and(|action| action == TAKE_COPY) {
        return take_wanted_copy();
    }

    if action.as_ref().is_some_and(|action| action == SEND_COPY) {
        return send_wanted_copy();
    }

    if action.as_ref().is_some_and(|action| action == RUN_FOR_APP) {
        return run_for_app(env::args_os().skip(2));
    }

    if action
        .as_ref()
        .is_some_and(|action| action == FINISH_UPDATE)
    {
        return Ok(runtime_update::finish(env::args_os().skip(2)).await?);
    }

    if action.as_ref().is_some_and(|action| action == FETCH_TOOLS) {
        let installation = Installation::of(&env::current_exe()?, RELEASES, VERSION);
        return Ok(installation.fetch_tools().await?);
    }

    if action.is_some_and(|action| action == LOGIN_TOKEN) {
        return print_login_token(env::args_os().skip(2)).await;
    }

    let arguments = Arguments::parse();
    if let Some(Action::Join) = arguments.action {
        return join(&arguments.folders.socket()?).await;
    }

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let folders = Folders::open(arguments.folders)?;
    let git = git_program(None);
    let beside = env::current_exe()?;
    let program =
        |chosen: Option<PathBuf>, name| chosen.unwrap_or_else(|| beside.with_file_name(name));
    let keeper = program(arguments.keeper, "runtime_keeper");
    let proxy = program(arguments.proxy, "runtime_proxy");
    let mcp = program(arguments.mcp, "runtime_mcp");
    let sandbox = program(arguments.sandbox, "runtime_sandbox");
    let nono = find_nono(arguments.nono);
    let bubblewrap = find_bubblewrap(arguments.bubblewrap);
    let restic = find_restic(arguments.restic);
    let apps = installed_apps(arguments.apps, &beside)?;
    let own = [&beside, &keeper, &proxy, &mcp, &sandbox, &restic];
    let programs = own.into_iter().chain(&nono).chain(&bubblewrap);
    let programs = programs.map(PathBuf::as_path);
    let programs = programs.chain(apps.servers());
    let programs = programs.chain([git]).map(path::absolute);
    let programs = programs.collect::<Result<Vec<_>, _>>()?;
    let proxy = Proxy::new(
        proxy,
        folders.runtime().to_owned(),
        folders.data().join("spending"),
        VERSION,
    );
    let sandbox = Sandbox {
        program: sandbox,
        nono,
        bubblewrap,
        checked: Default::default(),
        programs,
        own_version: find_own_version(&beside),
        data_folder: folders.data().to_owned(),
        runtime_folder: folders.runtime().to_owned(),
    };
    let default_harness = HarnessId::new(arguments.default_harness);
    if Harness::from_id(&default_harness).is_none() {
        bail!(
            "Mycelium Runtime has no agent called {default_harness}. Choose another one with --default-harness"
        );
    }

    let mut setup = Setup::new(
        folders.data().to_owned(),
        keeper,
        proxy,
        sandbox,
        mcp.clone(),
        restic,
        default_harness,
    );
    let app_programs = match arguments.app_programs {
        Some(folder) => path::absolute(folder)?,
        None => beside.parent().unwrap_or(Path::new("/")).to_owned(),
    };
    setup.desktop_apps = DesktopApps::new(&app_programs, apps.named_servers());
    let (network, arriving) =
        Network::open(folders.data(), mcp, !arguments.no_public_relays, VERSION).await?;
    let chats = Chats::open(setup, network.clone(), arriving).await?;
    let setup = chats.setup().clone();
    let telling = network.clone();
    tokio::spawn(async move {
        let gaps = setup.sandbox.gaps().await;
        telling.routing().tell_sandbox_gaps(gaps);
    });
    let socket = Socket::bind(folders.socket())?;
    let questions = chats.setup().proxy.listen()?;
    let apps = apps::Running::start(apps, &folders, &chats, &network);
    println!("Listening on {}", folders.socket().display());
    let installation = Installation::of(&beside, &arguments.releases, VERSION);
    if let Err(error) = installation.started() {
        eprintln!("The update could not be told that this version works: {error}");
    }

    tokio::spawn(network.clone().keep_updated(installation));

    tokio::select! {
        () = chats.answer_proxy(questions) => {}
        () = socket.serve(chats.clone(), network) => {}
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }

    tokio::join!(apps.stop(), chats.close_import());
    Ok(())
}

fn installed_apps(chosen: Option<PathBuf>, server: &Path) -> Result<Installed> {
    let programs = server.parent().unwrap_or(Path::new("/"));
    if let Some(folder) = chosen {
        let found = Installed::read(&folder, programs);
        return found.with_context(|| format!("Could not read the apps in {}", folder.display()));
    }

    let folder = programs.join("../share/mycelium-runtime/apps");
    match Installed::read(&folder, programs) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Installed::default()),
        found => Ok(found?),
    }
}
