//! Keeps logins out of sandboxes, except for agents that share theirs. The agent of a chat
//! gets placeholders in a folder of its own, and `runtime_sandbox` asks this program for the
//! token that belongs in a request.

use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs::{File, OpenOptions, TryLockError},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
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
    blocking::blocking,
    chat::read_entries,
    chats::login_spec,
    clock::{now, since_boot},
    files::write_private,
    folders::{make_private, make_private_again},
    moves::is_agent_elsewhere,
    setup::Setup,
};

/// The argument that has the server's own program print a token. After it come the agent,
/// its login folder and the address that the request goes to.
pub const LOGIN_TOKEN: &str = "login-token";
const LOOKED_AT_EVERY: Duration = Duration::from_secs(5);
/// Between two tries to renew a login that has ended.
const LONGEST_PAUSE: Duration = Duration::from_secs(2 * 60);
/// How often a renewal is tried before the token ends.
const TRIES: u32 = 5;
/// How long a request waits for its login to be renewed. A sandbox gives
/// [`LOGIN_TOKEN`] a minute.
const RENEWED_WITHIN: Duration = Duration::from_secs(45);
const TRIED_AGAIN: Duration = Duration::from_millis(500);
const LOCK_TRIED_AGAIN: Duration = Duration::from_millis(50);
/// How long a login that another program uses is waited for.
const TURN_WITHIN: Duration = Duration::from_secs(25);
const IN_USE: &str = "Another program has been using this login for 25 seconds";

/// What [`LOGIN_TOKEN`] does. It runs in the folder of a chat, so it leaves that first.
/// It can run where every file is read-only.
/// If the token has ended, it waits for the server to renew the login.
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
    let token = lasting_token(harness, &login, &address).await?;
    io::stdout().write_all(token.secret.expose().as_bytes())?;
    Ok(())
}

async fn lasting_token(harness: Harness, login: &Path, address: &str) -> Result<Token> {
    let token = match current_token(harness, login, address) {
        Err(LoginError::Unreadable(_)) => {
            sleep(TRIED_AGAIN).await;
            current_token(harness, login, address)?
        }
        token => token?,
    };
    if !has_ended(&token) {
        return Ok(token);
    }

    let renewed = async {
        loop {
            sleep(TRIED_AGAIN).await;
            let token = current_token(harness, login, address);
            if let Ok(token) = token
                && !has_ended(&token)
            {
                return token;
            }
        }
    };
    let renewed = timeout(RENEWED_WITHIN, renewed).await;
    renewed.with_context(|| {
        format!(
            "The login of {} has ended and was not renewed",
            harness.name()
        )
    })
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
/// that renew the same login can sign each other out. Fails with
/// [`io::ErrorKind::TimedOut`] if another program keeps it for too long.
pub async fn turn(login: &Path) -> io::Result<File> {
    let login = login.to_owned();
    let file = blocking(move || turn_file(&login)).await?;
    let taken = async {
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(()),
                Err(TryLockError::WouldBlock) => sleep(LOCK_TRIED_AGAIN).await,
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
    };
    let taken = timeout(TURN_WITHIN, taken).await;
    taken.unwrap_or_else(|_| Err(in_use()))?;
    Ok(file)
}

fn in_use() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, IN_USE)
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

/// Moves the login that chats of an earlier version kept their sessions with to a folder
/// of its own, once. Nothing else goes along, because those chats could change it. While an
/// agent that they started runs, it stays where it is, for every chat. One that can never
/// be moved is never used again.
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
        let begun = since_boot();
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

            if since_boot().saturating_sub(begun) > TURN_WITHIN {
                return Err(in_use().into());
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
    let shared = spec.shared_login.clone();
    blocking(move || shared.iter().try_for_each(|it| make_private_again(it))).await?;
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

/// When each login folder of this machine was last tried, for all chats that use it.
#[derive(Default)]
pub struct Renewals(Mutex<BTreeMap<PathBuf, Arc<tokio::sync::Mutex<Tries>>>>);

impl Renewals {
    fn of(&self, login: &Path) -> Arc<tokio::sync::Mutex<Tries>> {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.entry(login.to_owned()).or_default().clone()
    }
}

/// The tries to renew one login since it became due. Times count from the machine's start.
#[derive(Default)]
struct Tries {
    pause: Duration,
    next: Duration,
    has_ended: bool,
}

impl Tries {
    /// Whether to try now, for a token that lasts for `left`. The end of the token starts
    /// the count again, because requests wait from then on.
    fn is_next_due(&mut self, left: Duration, now: Duration) -> bool {
        if left.is_zero() && !self.has_ended {
            *self = Self {
                has_ended: true,
                ..Self::default()
            };
        }

        now >= self.next
    }

    fn count(&mut self, harness: Harness, now: Duration) {
        self.pause = if self.has_ended {
            (self.pause * 2).clamp(LOOKED_AT_EVERY, LONGEST_PAUSE)
        } else {
            harness.renews_before_end() / TRIES
        };
        self.next = now + self.pause;
    }
}

/// Renews a login as long as this exists.
pub struct KeptLogin {
    _kept: oneshot::Sender<()>,
}

impl KeptLogin {
    pub fn new(setup: Arc<Setup>, harness: Harness, login: PathBuf) -> Self {
        let (kept, mut dropped) = oneshot::channel();
        tokio::spawn(async move {
            let tries = setup.renewals.of(&login);
            loop {
                if let Ok(mut tries) = tries.try_lock() {
                    match time_left(harness, &login).await {
                        Some(left) if left <= harness.renews_before_end() => {
                            if tries.is_next_due(left, since_boot()) {
                                renew_in_time(&setup, harness, &login).await;
                                tries.count(harness, since_boot());
                            }
                        }
                        _ => *tries = Tries::default(),
                    }
                }

                tokio::select! {
                    _ = &mut dropped => return,
                    () = sleep(LOOKED_AT_EVERY) => {}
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{fs, pin::pin};

    use tokio::time::Instant;

    use super::*;

    const ADDRESS: &str = "https://chatgpt.com";

    fn write_login(login: &Path, token: &str, year: u16) {
        let file = format!(
            r#"{{"tokens":{{"id_token":"made-up-id","access_token":"{token}","refresh_token":"made-up-refresh","account_id":"made-up-account"}},"last_refresh":"{year}-01-01T09:00:00Z"}}"#
        );
        fs::write(login.join("auth.json"), file).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_waits_for_a_renewal_that_nobody_has_begun() {
        let login = tempfile::tempdir().unwrap();
        write_login(login.path(), "made-up-ended", 2020);
        let mut waiting = pin!(lasting_token(Harness::Codex, login.path(), ADDRESS));
        let early = timeout(RENEWED_WITHIN / 2, waiting.as_mut()).await;
        assert!(early.is_err());

        write_login(login.path(), "made-up-renewed", 2099);

        let token = waiting.await.unwrap();
        assert_eq!(token.secret.expose(), "made-up-renewed");
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_reads_a_login_again_that_is_being_written() {
        let login = tempfile::tempdir().unwrap();
        fs::write(login.path().join("auth.json"), r#"{"tokens":"#).unwrap();
        let mut waiting = pin!(lasting_token(Harness::Codex, login.path(), ADDRESS));
        let early = timeout(TRIED_AGAIN / 2, waiting.as_mut()).await;
        assert!(early.is_err());

        write_login(login.path(), "made-up-written", 2099);

        let token = waiting.await.unwrap();
        assert_eq!(token.secret.expose(), "made-up-written");
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_fails_if_nobody_renews_its_login() {
        let login = tempfile::tempdir().unwrap();
        write_login(login.path(), "made-up-ended", 2020);
        let asked_at = Instant::now();

        let refused = lasting_token(Harness::Codex, login.path(), ADDRESS).await;

        let told = format!("{:#}", refused.unwrap_err());
        assert!(told.starts_with("The login of Codex has ended and was not renewed"));
        assert!(!told.contains("made-up"));
        assert!(asked_at.elapsed() >= RENEWED_WITHIN);
    }

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn a_login_that_ends_after_a_failed_try_is_tried_at_once_and_then_ever_more_rarely() {
        let mut tries = Tries::default();
        assert!(tries.is_next_due(seconds(60), seconds(1000)));
        tries.count(Harness::Codex, seconds(1000));
        assert!(!tries.is_next_due(seconds(55), seconds(1005)));

        let tried_at: Vec<u64> = (1060..1400)
            .step_by(5)
            .filter(|at| {
                let is_due = tries.is_next_due(Duration::ZERO, seconds(*at));
                if is_due {
                    tries.count(Harness::Codex, seconds(*at));
                }

                is_due
            })
            .collect();

        assert_eq!(tried_at, [1060, 1065, 1075, 1095, 1135, 1215, 1335]);
    }
}
