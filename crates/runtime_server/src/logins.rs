//! Keeps logins out of sandboxes. The agent of a chat gets placeholders in a folder of its
//! own, and `runtime_sandbox` asks this program for the token that belongs in a request.

use std::{
    env,
    ffi::OsString,
    fs::{File, OpenOptions, TryLockError},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use runtime_harness::{
    harness::Harness,
    login::{LoginError, Token, current_token, ends_at, move_login, renew, write_placeholders},
    spec::Spec,
};
use runtime_log::Log;
use runtime_protocol::{
    command::FollowFrom,
    id::{AccountId, HarnessId, MachineId, Timestamp},
    log::{AgentStarting, Entry, Event},
};
use tempfile::TempDir;
use tokio::{
    sync::oneshot,
    time::{sleep, timeout},
};

use crate::{
    blocking::blocking, chat::read_entries, chats::login_spec, clock::now, files::write_private,
    folders::make_private, moves::is_agent_elsewhere, setup::Setup,
};

/// The argument that has the server's own program print a token. After it come the agent,
/// its login folder and the address that the request goes to.
pub const LOGIN_TOKEN: &str = "login-token";
const LOOKED_AT_EVERY: Duration = Duration::from_secs(2 * 60);
/// How often a renewal is tried before the token ends.
const TRIES: u32 = 5;
/// How long a request waits while its login is being renewed. A sandbox gives
/// [`LOGIN_TOKEN`] a minute.
const RENEWED_WITHIN: Duration = Duration::from_secs(45);
const TRIED_AGAIN: Duration = Duration::from_millis(100);

/// What [`LOGIN_TOKEN`] does. It runs in the folder of a chat, so it leaves that first.
/// It can run where every file is read-only.
/// If the token has ended, it waits for whoever is renewing the login.
pub async fn print_login_token(mut arguments: impl Iterator<Item = OsString>) -> Result<()> {
    env::set_current_dir("/")?;
    let harness = arguments.next().and_then(|it| it.into_string().ok());
    let harness = harness.and_then(|it| Harness::from_id(&HarnessId::new(it)));
    let harness = harness.context("Name an agent")?;
    let login = arguments.next().map(PathBuf::from);
    let login = login.filter(|login| login.is_absolute());
    let login = login.context("Give the full path of a login folder")?;
    let address = arguments.next().and_then(|it| it.into_string().ok());
    let address = address.context("Name the address of the request")?;
    let mut token = current_token(harness, &login, &address)?;
    if has_ended(&token) {
        if let Ok(file) = File::open(login.with_extension("lock")) {
            let renewed = async {
                while let Err(TryLockError::WouldBlock) = file.try_lock() {
                    sleep(TRIED_AGAIN).await;
                }
            };
            let _ = timeout(RENEWED_WITHIN, renewed).await;
        }

        token = current_token(harness, &login, &address)?;
        ensure!(
            !has_ended(&token),
            "The login of {} has ended and was not renewed",
            harness.name()
        );
    }

    io::stdout().write_all(token.secret.expose().as_bytes())?;
    Ok(())
}

fn has_ended(token: &Token) -> bool {
    token.ends_at.map(time_until) == Some(Duration::ZERO)
}

/// What a sandbox runs to get the token for requests to this address.
pub fn token_command(harness: Harness, login: &Path, address: &str) -> Result<Vec<String>> {
    let program = env::current_exe()?;
    let as_text = |path: &Path| path.to_str().map(str::to_owned);
    Ok(vec![
        as_text(&program).context("the path of this program is not valid text")?,
        LOGIN_TOKEN.to_owned(),
        harness.id().to_owned(),
        as_text(login).context("the login folder's path is not valid text")?,
        address.to_owned(),
    ])
}

/// Whose turn it is to look after a login folder, until the file is dropped. Two programs
/// that renew the same login can sign each other out. It is a file, because [`LOGIN_TOKEN`]
/// runs in a process of its own.
pub async fn turn(login: &Path) -> io::Result<File> {
    let login = login.to_owned();
    blocking(move || {
        let file = turn_file(&login)?;
        file.lock()?;
        Ok(file)
    })
    .await
}

fn turn_file(login: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false).mode(0o600);
    options.open(login.with_extension("lock"))
}

/// Where chats with a policy have a login. It stays there as long as this exists.
pub struct LoginPlace {
    pub folder: PathBuf,
    _stays: Option<File>,
}

impl LoginPlace {
    fn for_good(folder: PathBuf) -> Self {
        Self {
            folder,
            _stays: None,
        }
    }
}

/// What happens to a login if moving it fails in a way that can pass.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum IfNotMoved {
    TryAgain,
    /// It is never used again, because a person signs in anew or out.
    LeaveBehind,
}

/// What a login is prepared for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoginUse {
    Look,
    SignIn,
    SignOut,
}

/// A login that can be used as long as this exists.
pub struct PreparedLogin {
    pub spec: Spec,
    pub held: HeldLogin,
}

/// Keeps a login where it is, and what was prepared for it as it is.
#[derive(Default)]
pub struct HeldLogin {
    pub _place: Option<LoginPlace>,
    pub _turn: Option<File>,
    pub _sandbox: Option<TempDir>,
}

/// Moves the login that chats of an earlier version could see to a folder that no chat ever
/// saw, once. Nothing else goes along, because those chats could change it. While an agent
/// that sees the login runs, it stays where it is, for every chat. One that can never be
/// moved is never used again.
pub async fn place_login(
    setup: &Arc<Setup>,
    log: Arc<Log>,
    me: Option<MachineId>,
    harness: Harness,
    account: Option<AccountId>,
    if_not_moved: IfNotMoved,
) -> Result<LoginPlace> {
    let id = HarnessId::new(harness.id());
    let earlier = setup.earlier_login_folder(&id, account);
    let login = setup.sandboxed_login_folder(&id, account);
    if earlier == login || !is_still_there(&earlier, &login).await {
        return Ok(LoginPlace::for_good(login));
    }

    let (setup_here, from, to) = (setup.clone(), earlier.clone(), login.clone());
    let deciding = blocking(move || {
        make_private(&to)?;
        let lock = turn_file(&to)?;
        let is_used = || is_login_used(&log, &setup_here, me.as_ref(), harness, Some(&from));
        loop {
            if lock.try_lock().is_ok() {
                if !is_used()? {
                    return Ok((lock, false));
                }

                lock.unlock()?;
            }

            if lock.try_lock_shared().is_ok() {
                if is_used()? {
                    let has_to_stay = from.is_dir() && !moved_mark(&to).exists();
                    return anyhow::Ok((lock, has_to_stay));
                }

                lock.unlock()?;
            }

            thread::sleep(TRIED_AGAIN);
        }
    });
    let (lock, has_to_stay) = deciding.await?;
    if has_to_stay {
        return Ok(LoginPlace {
            folder: earlier,
            _stays: Some(lock),
        });
    }

    if !is_still_there(&earlier, &login).await {
        return Ok(LoginPlace::for_good(login));
    }

    let mut spec = login_spec(harness, Some(login.clone()), String::new());
    setup.sandbox.prepare_login(&login, &mut spec).await?;
    if let Err(error) = move_login(harness, &earlier, &spec).await {
        if !error.is_lasting() && if_not_moved == IfNotMoved::TryAgain {
            return Err(error.into());
        }

        eprintln!(
            "Chats of {} with a policy need a new sign-in: {error}",
            harness.name()
        );
    }

    let mark = moved_mark(&login);
    blocking(move || write_private(&mark, b"")).await?;
    Ok(LoginPlace::for_good(login))
}

/// Whether an agent that runs here was started with this login folder. `None` is
/// the harness's own.
pub fn is_login_used(
    log: &Log,
    setup: &Setup,
    me: Option<&MachineId>,
    harness: Harness,
    login: Option<&PathBuf>,
) -> runtime_log::Result<bool> {
    let chats = log.chats(&Default::default())?;
    let with_agent = chats
        .into_iter()
        .filter(|(chat, state)| state.has_agent() && setup.agent_folder(*chat).exists());
    for (chat, state) in with_agent {
        let agent = state.agent.map(|agent| agent.harness);
        let Some(agent) = agent.filter(|agent| agent.as_str() == harness.id()) else {
            continue;
        };
        let entries = read_entries(log, chat, FollowFrom::Start)?;
        let account = newest_start(&entries).and_then(|start| start.account);
        let used = setup
            .login_outside(chat, &agent, account)
            .or_else(|| setup.used_login(chat, &agent));
        if used.as_ref() != login {
            continue;
        }

        if !is_agent_elsewhere(&entries, me) {
            return Ok(true);
        }
    }

    Ok(false)
}

fn newest_start(entries: &[Entry]) -> Option<AgentStarting> {
    let events = entries.iter().rev().filter_map(|entry| entry.read().ok()?);
    let mut starts = events.filter_map(|event| match event {
        Event::AgentStarting(starting) => Some(starting),
        _ => None,
    });
    starts.next()
}

async fn is_still_there(earlier: &Path, login: &Path) -> bool {
    let (earlier, mark) = (earlier.to_owned(), moved_mark(login));
    blocking(move || earlier.is_dir() && !mark.exists()).await
}

fn moved_mark(login: &Path) -> PathBuf {
    login.with_extension("moved")
}

/// Renews a login as long as this exists.
pub struct KeptLogin {
    _kept: oneshot::Sender<()>,
}

impl KeptLogin {
    pub fn new(setup: Arc<Setup>, harness: Harness, login: PathBuf) -> Self {
        let (kept, mut dropped) = oneshot::channel();
        tokio::spawn(async move {
            loop {
                if is_renewal_due(harness, &login).await {
                    renew_in_time(&setup, harness, &login).await;
                }

                let wait = match time_left(harness, &login).await {
                    Some(Duration::ZERO) | None => LOOKED_AT_EVERY,
                    Some(left) => match left.saturating_sub(harness.renews_before_end()) {
                        Duration::ZERO => harness.renews_before_end() / TRIES,
                        due => due,
                    },
                };
                tokio::select! {
                    _ = &mut dropped => return,
                    () = sleep(wait.min(LOOKED_AT_EVERY)) => {}
                }
            }
        });
        Self { _kept: kept }
    }
}

/// Puts placeholders for the hidden login in the folder of a chat, once that login lasts
/// for a while. The spec needs its wrapper, because the chat's agent can change that folder.
/// Without a login there are none, and the agent says that it is signed out.
pub async fn prepare_placeholders(setup: &Arc<Setup>, spec: &Spec) -> Result<()> {
    let Some(login) = spec.hidden_login.clone() else {
        return Ok(());
    };
    let harness = spec.harness;
    if is_renewal_due(harness, &login).await {
        let setup = setup.clone();
        let looking = tokio::spawn(async move { renew_in_time(&setup, harness, &login).await });
        let _ = looking.await;
    }

    match write_placeholders(spec).await {
        Err(error @ LoginError::NotSupported(_)) => Err(error.into()),
        Err(error) => {
            eprintln!("{} gets no login in its sandbox: {error}", harness.name());
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

/// Has the agent renew a login if that is still due, in the sandbox of its login folder.
async fn renew_in_time(setup: &Setup, harness: Harness, login: &Path) {
    let looking = async {
        let _turn = turn(login).await?;
        if is_renewal_due(harness, login).await {
            let mut spec = login_spec(harness, Some(login.to_owned()), String::new());
            setup.sandbox.prepare_login(login, &mut spec).await?;
            renew(&spec).await?;
        }

        anyhow::Ok(())
    };
    if let Err(error) = looking.await {
        eprintln!("A login of {} was not renewed: {error:#}", harness.name());
    }
}

async fn is_renewal_due(harness: Harness, login: &Path) -> bool {
    let left = time_left(harness, login).await;
    left.is_some_and(|left| left <= harness.renews_before_end())
}

/// Until the first token of a login ends. `None` if there is nothing to renew.
async fn time_left(harness: Harness, login: &Path) -> Option<Duration> {
    let login = login.to_owned();
    let end = blocking(move || ends_at(harness, &login)).await.ok()??;
    Some(time_until(end))
}

fn time_until(end: Timestamp) -> Duration {
    Duration::from_millis(end.0.saturating_sub(now().0))
}
