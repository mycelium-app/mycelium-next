//! Keeps an account's login away from a chat. The chat's agent gets placeholders, and
//! whoever passes its requests on puts the current token into them.
//!
//! This reads tokens, so nothing here is logged, and no error repeats what a file says.

use std::{
    collections::BTreeMap,
    fmt::Display,
    fs::{self, Metadata},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jiff::Timestamp as Instant;
use runtime_protocol::{
    id::{ModelId, Timestamp},
    mcp::Secret,
    providers::{ANTHROPIC, KeyForm, MISTRAL, OPENAI, OPENCODE, Provider},
};
use rusqlite::{Connection, Error as SqlError, ErrorCode, OpenFlags, OptionalExtension};
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use thiserror::Error;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

use crate::{
    harness::{Harness, ProgramMissing},
    inspect::inspect,
    plain_file::read_plain,
    process_group::ProcessGroup,
    setup::launch,
    sign_in::{run, sign_out},
    spec::Spec,
    wire::{self, Envelope},
};

const CLAUDE_FILE: &str = ".credentials.json";
/// The file can also hold keys of plugins and MCP servers.
const CLAUDE_LOGIN: &str = "claudeAiOauth";
/// What else Claude Code remembers, beside its sessions.
const CLAUDE_STATE_FILE: &str = ".claude.json";
const CODEX_FILE: &str = "auth.json";
const CODEX_CLAIMS: &str = "https://api.openai.com/auth";
const VIBE_KEY_VARIABLE: &str = MISTRAL
    .key_variable
    .expect("Mistral takes a key from a variable");
const VIBE_KEY_FILE: &str = ".env";
const VIBE_CHOICE_FILE: &str = "auth_mechanism.json";
const VIBE_TOKEN_FILE: &str = "oidc_tokens.json";
/// Vibe reads the first if both are equally new.
const VIBE_ENTRIES: [&str; 2] = ["cli-oidc:v1:tokens:fallback", "cli-oidc:v1:tokens"];
const READ_FROM_OPENCODE: [&Provider; 4] = [&OPENAI, &ANTHROPIC, &MISTRAL, &OPENCODE];
/// Where OpenCode 2 keeps its logins: those of providers, and those of its own service.
const OPENCODE_LOGINS: [&str; 4] = ["credential", "account_state", "account", "control_account"];
const OPENCODE_FOLDER: &str = "opencode";
/// Where OpenCode 1 kept its logins.
const OPENCODE_OLD_FILE: &str = "opencode/auth.json";
/// The placeholders that OpenCode was given. A chat cannot change this file.
const OPENCODE_TOLD_FILE: &str = "placeholders.json";
/// How OpenCode names its sign-in with ChatGPT.
const OPENCODE_CHATGPT: &str = "chatgpt-token-sharing";
/// An agent does not read this one, because it finds its placeholder in a file.
const UNREAD_VARIABLE: &str = "MYCELIUM_LOGIN";
const PLACEHOLDER: &str = "placeholder";
/// The end of the year 2099, in seconds. No agent renews a placeholder.
const FAR_AWAY: u64 = 4_102_444_799;
/// A longer file or value is no login.
const LONGEST_LOGIN: u64 = 1024 * 1024;
const LONGEST_STATE: u64 = 16 * 1024 * 1024;
/// A sandbox takes up to a minute to start on a busy machine.
const START_PATIENCE: Duration = Duration::from_secs(3 * 60);
/// Counts from the start of the renewal: a login can be lost if its renewal is cut off.
const RENEWAL_PATIENCE: Duration = Duration::from_secs(60);

#[derive(Debug, Error)]
pub enum LoginError {
    #[error(transparent)]
    ProgramMissing(#[from] ProgramMissing),
    #[error("{0} is not signed in. Sign in first")]
    NotSignedIn(&'static str),
    /// What is there is no login.
    #[error("The login of {0} could not be read. Sign in again")]
    Unreadable(&'static str),
    #[error("{0} is signed in in a way that a chat with a policy cannot use. Use an API key")]
    NotSupported(&'static str),
    #[error("{0} did not renew its login. It may be offline, or you have to sign in again")]
    NotRenewed(&'static str),
    #[error("{0} did not take the placeholder for its login")]
    NotHidden(&'static str),
    #[error("The login of {0} could not be moved. Try again")]
    NotMoved(&'static str),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl LoginError {
    /// Whether only a new sign-in helps. After any other error, trying again can work.
    pub fn is_lasting(&self) -> bool {
        match self {
            Self::Unreadable(_) | Self::NotSupported(_) => true,
            Self::ProgramMissing(_)
            | Self::NotSignedIn(_)
            | Self::NotRenewed(_)
            | Self::NotHidden(_)
            | Self::NotMoved(_)
            | Self::Io(_) => false,
        }
    }
}

/// What requests to one address need, so that they use an account's login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderLogin {
    /// Without a path, such as `https://api.mistral.ai`.
    pub address: String,
    pub header: &'static str,
    /// The value of the header, with `{}` for the token.
    pub format: &'static str,
    /// The agent finds its placeholder in this variable, or does not read it.
    pub variable: &'static str,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub secret: Secret,
    /// `None` for a key, which needs no renewal.
    pub ends_at: Option<Timestamp>,
}

struct StoredLogin {
    use_it: ProviderLogin,
    token: Token,
}

impl StoredLogin {
    fn bearer(address: &str, variable: &'static str, secret: &str, ends_at: Option<u64>) -> Self {
        Self {
            use_it: ProviderLogin {
                address: address.to_owned(),
                header: KeyForm::Bearer.header(),
                format: KeyForm::Bearer.format(),
                variable,
            },
            token: Token {
                secret: Secret::new(secret),
                ends_at: ends_at.map(Timestamp),
            },
        }
    }
}

fn address_of(provider: &Provider) -> String {
    format!("https://{}", provider.host)
}

/// The token that a login folder holds now, for requests to this address.
pub fn current_token(harness: Harness, folder: &Path, address: &str) -> Result<Token, LoginError> {
    let mut logins = stored(harness, folder)?.into_iter();
    let login = logins.find(|login| login.use_it.address == address);
    let login = login.ok_or(LoginError::NotSignedIn(harness.name()))?;
    Ok(login.token)
}

/// When the first token of a login folder ends. `None` if none of them does.
pub fn ends_at(harness: Harness, folder: &Path) -> Result<Option<Timestamp>, LoginError> {
    let logins = stored(harness, folder)?;
    Ok(logins.iter().filter_map(|login| login.token.ends_at).min())
}

/// Puts placeholders into the chat's own folder, [`Spec::login`], in place of
/// [`Spec::hidden_login`], also in place of those for another account. Does nothing without
/// a hidden login. The spec needs its wrapper, because OpenCode is started if its
/// placeholders change.
pub async fn write_placeholders(spec: &Spec) -> Result<(), LoginError> {
    let (Some(folder), Some(hidden)) = (&spec.login, &spec.hidden_login) else {
        return Ok(());
    };
    let name = spec.harness.name();
    stored(spec.harness, hidden)?;
    match spec.harness {
        Harness::Codex => {
            let login = codex_file(hidden)?;
            write(folder, CODEX_FILE, &codex_placeholder(&login))?;
        }
        Harness::Vibe => {
            let is_key = vibe_key(hidden)?.is_some();
            if !is_key {
                let tokens = vibe_tokens(hidden)?.ok_or(LoginError::NotSignedIn(name))?;
                write(folder, VIBE_TOKEN_FILE, &vibe_placeholder(&tokens))?;
            }

            write(folder, VIBE_CHOICE_FILE, &vibe_choice(is_key))?;
        }
        Harness::OpenCode => {
            let credentials = opencode_credentials(hidden)?.unwrap_or_default();
            let placeholders: Vec<_> = credentials
                .iter()
                .filter(|credential| credential.is_chatgpt())
                .map(opencode_placeholder)
                .collect();
            let wanted = Value::from(placeholders);
            let told = read(spec.harness, &folder.join(OPENCODE_TOLD_FILE))?;
            let told: Value = told.map_or(json!([]), |it| {
                serde_json::from_str(&it).unwrap_or_default()
            });
            if told == wanted {
                return Ok(());
            }

            if told != json!([]) {
                let signed_out = sign_out(spec).await;
                signed_out.map_err(|_| LoginError::NotHidden(name))?;
            }

            if wanted != json!([]) && !opencode_import(spec, &wanted).await? {
                return Err(LoginError::NotHidden(name));
            }

            write(folder, OPENCODE_TOLD_FILE, &wanted)?;
        }
        Harness::ClaudeCode | Harness::Mock => return Err(LoginError::NotSupported(name)),
    }

    Ok(())
}

/// Moves the login from this folder to where the spec has it, and nothing else that is there.
/// `false` if there is none. A login that the new folder has already stays. If this is
/// interrupted, one of the folders has the login, and it can be called again, as after an
/// error that is not [lasting](LoginError::is_lasting). The spec needs
/// its wrapper, because OpenCode is started for this. A login of OpenCode that a chat could
/// not use without seeing it is removed.
pub async fn move_login(harness: Harness, from: &Path, spec: &Spec) -> Result<bool, LoginError> {
    let name = harness.name();
    let to = spec.shared_login.as_ref().or(spec.login.as_ref());
    let to = to.ok_or(LoginError::NotMoved(name))?;
    match harness {
        Harness::ClaudeCode => {
            let Some(text) = read(harness, &from.join(CLAUDE_FILE))? else {
                return Ok(false);
            };
            let mut file: Value =
                serde_json::from_str(&text).map_err(|_| LoginError::Unreadable(name))?;
            let login = file.get_mut(CLAUDE_LOGIN).map(Value::take);
            let Some(login) = login.filter(Value::is_object) else {
                return Ok(false);
            };
            if found(&to.join(CLAUDE_FILE))?.is_none() {
                write(to, CLAUDE_FILE, &json!({ CLAUDE_LOGIN: login }))?;
            }
        }
        Harness::Codex => {
            let Some(login) = read(harness, &from.join(CODEX_FILE))? else {
                return Ok(false);
            };
            if found(&to.join(CODEX_FILE))?.is_none() {
                write(to, CODEX_FILE, &login)?;
            }
        }
        Harness::Vibe => {
            let key = vibe_kept_key(from)?;
            let tokens = read(harness, &from.join(VIBE_TOKEN_FILE))?;
            if key.is_none() && tokens.is_none() {
                return Ok(false);
            }

            if found(&to.join(VIBE_CHOICE_FILE))?.is_none() {
                if let Some(tokens) = tokens {
                    write(to, VIBE_TOKEN_FILE, &tokens)?;
                }

                if let Some(key) = key {
                    if key.contains(['\'', '\\']) {
                        return Err(LoginError::Unreadable(name));
                    }

                    write(to, VIBE_KEY_FILE, &format!("{VIBE_KEY_VARIABLE}='{key}'\n"))?;
                }

                let is_key = vibe_key(from)?.is_some();
                write(to, VIBE_CHOICE_FILE, &vibe_choice(is_key))?;
            }
        }
        Harness::OpenCode => {
            let credentials = match opencode_credentials(from)? {
                Some(credentials) => credentials,
                None => opencode_old_credentials(from)?,
            };
            if credentials.is_empty() {
                return Ok(false);
            }

            let usable = credentials.iter().filter(|it| opencode_login(it).is_some());
            let usable: Vec<_> = usable.collect();
            if usable.is_empty() {
                return Err(LoginError::NotSupported(name));
            }

            let there = opencode_credentials(to)?.unwrap_or_default();
            let is_new =
                |login: &&OpenCodeCredential| there.iter().all(|it| it.provider != login.provider);
            let missing = usable.into_iter().filter(is_new);
            let logins: Vec<_> = missing.map(opencode_without_settings).collect();
            let has_imported =
                logins.is_empty() || opencode_import(spec, &Value::from(logins.as_slice())).await?;
            let moved = opencode_credentials(to)?.unwrap_or_default();
            let is_moved = |login: &Value| {
                moved
                    .iter()
                    .any(|it| login["integrationID"] == it.provider.as_str())
            };
            if !has_imported || !logins.iter().all(is_moved) {
                return Err(LoginError::NotMoved(name));
            }
        }
        Harness::Mock => return Err(LoginError::NotSupported(name)),
    }

    remove_login(harness, from)?;
    Ok(true)
}

/// Removes what [`move_login`] moves from a folder, also if it is no login, without
/// starting the agent. Sessions stay, except in a database of OpenCode that is broken. Does
/// nothing without a login or a folder, or for an agent whose login cannot be moved.
pub fn remove_login(harness: Harness, folder: &Path) -> Result<(), LoginError> {
    match harness {
        Harness::ClaudeCode => remove(folder, &[CLAUDE_FILE])?,
        Harness::Codex => remove(folder, &[CODEX_FILE])?,
        Harness::Vibe => remove(folder, &[VIBE_KEY_FILE, VIBE_TOKEN_FILE, VIBE_CHOICE_FILE])?,
        Harness::OpenCode => {
            let place = found(&folder.join(OPENCODE_FOLDER))?;
            if place.is_some_and(|place| !place.is_dir()) {
                return Ok(remove(folder, &[OPENCODE_FOLDER])?);
            }

            match opencode_forget(folder) {
                Err(error) if error.is_lasting() => opencode_remove_databases(folder)?,
                forgotten => forgotten?,
            }

            remove(folder, &[OPENCODE_OLD_FILE])?;
        }
        Harness::Mock => {}
    }

    Ok(())
}

/// Makes an agent with a [`Spec::shared_login`] ask again whose login it uses, because
/// another account can be signed in there by now. `folder` is its [`Spec::login`], and no
/// agent may run there. What else it remembers stays, unless that cannot be read.
pub fn forget_account(folder: &Path) -> io::Result<()> {
    let text = match read_plain(&folder.join(CLAUDE_STATE_FILE), LONGEST_STATE) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        text => text.unwrap_or_default(),
    };
    let Ok(Value::Object(mut state)) = serde_json::from_str(&text) else {
        return remove(folder, &[CLAUDE_STATE_FILE]);
    };
    if state.remove("oauthAccount").is_none() {
        return Ok(());
    }

    write(folder, CLAUDE_STATE_FILE, &Value::Object(state))
}

/// Makes the agent renew the login in [`Spec::login`], and returns when the new token
/// ends. `None` if it holds only keys. Most agents renew a token only shortly before its
/// end, see [`Harness::renews_before_end`].
pub async fn renew(spec: &Spec) -> Result<Option<Timestamp>, LoginError> {
    let harness = spec.harness;
    let name = harness.name();
    let folder = spec.login.clone().ok_or(LoginError::NotSignedIn(name))?;
    let logins = read_stored(harness, &folder).await?;
    let ending = logins.into_iter().filter(|it| it.token.ends_at.is_some());
    let Some(old) = ending.min_by_key(|login| login.token.ends_at) else {
        return Ok(None);
    };

    if harness == Harness::Codex {
        renew_codex(spec).await?;
    } else {
        inspect(spec).await;
    }

    let logins = read_stored(harness, &folder).await?;
    let is_new = |login: &&StoredLogin| {
        login.use_it.address == old.use_it.address
            && login.token.secret.expose() != old.token.secret.expose()
    };
    match logins.iter().find(is_new) {
        Some(_) => Ok(logins.iter().filter_map(|it| it.token.ends_at).min()),
        None => Err(LoginError::NotRenewed(name)),
    }
}

/// The requests of a chat that its model and its sign-in need. Empty if the hidden login
/// cannot be read: the agent then says that it is not signed in.
pub(crate) fn needed(
    harness: Harness,
    hidden: &Path,
    model: Option<&ModelId>,
) -> Vec<ProviderLogin> {
    let provider = model.and_then(|model| model.as_str().split('/').next());
    let address = provider.and_then(read_from_opencode).map(address_of);
    let logins = stored(harness, hidden).unwrap_or_default().into_iter();
    let logins = logins.map(|login| login.use_it);
    logins
        .filter(|login| {
            harness != Harness::OpenCode || address.as_deref() == Some(login.address.as_str())
        })
        .collect()
}

fn stored(harness: Harness, folder: &Path) -> Result<Vec<StoredLogin>, LoginError> {
    let name = harness.name();
    let logins = match harness {
        Harness::Codex => vec![codex_login(&codex_file(folder)?)?],
        Harness::Vibe => match (vibe_key(folder)?, vibe_tokens(folder)?) {
            (Some(key), _) => {
                let address = address_of(&MISTRAL);
                vec![StoredLogin::bearer(&address, VIBE_KEY_VARIABLE, &key, None)]
            }
            (None, Some(tokens)) => vec![vibe_login(&tokens)?],
            (None, None) => Vec::new(),
        },
        Harness::OpenCode => {
            let credentials = opencode_credentials(folder)?.unwrap_or_default();
            let logins: Vec<_> = credentials.iter().filter_map(opencode_login).collect();
            if logins.is_empty() && !credentials.is_empty() {
                return Err(LoginError::NotSupported(name));
            }

            logins
        }
        Harness::ClaudeCode | Harness::Mock => return Err(LoginError::NotSupported(name)),
    };
    if logins.is_empty() {
        return Err(LoginError::NotSignedIn(name));
    }

    Ok(logins)
}

async fn read_stored(harness: Harness, folder: &Path) -> Result<Vec<StoredLogin>, LoginError> {
    let folder = folder.to_owned();
    let read = tokio::task::spawn_blocking(move || stored(harness, &folder)).await;
    read.map_err(io::Error::other)?
}

/// `None` if there is no such file.
fn read(harness: Harness, path: &Path) -> Result<Option<String>, LoginError> {
    match read_plain(path, LONGEST_LOGIN) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            Err(LoginError::Unreadable(harness.name()))
        }
        Err(error) => Err(error.into()),
    }
}

/// Replaces what an agent left at the place, also a link.
fn write(folder: &Path, name: &str, content: &impl Display) -> io::Result<()> {
    let mut file = NamedTempFile::new_in(folder)?;
    write!(file, "{content}")?;
    file.as_file().sync_all()?;
    file.persist(folder.join(name))?;
    Ok(())
}

/// `None` only if nothing is there.
fn found(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        found => found.map(Some),
    }
}

fn remove(folder: &Path, names: &[&str]) -> io::Result<()> {
    for name in names {
        let file = folder.join(name);
        match found(&file)? {
            Some(it) if it.is_dir() => fs::remove_dir_all(file)?,
            Some(_) => fs::remove_file(file)?,
            None => {}
        }
    }

    Ok(())
}

fn placeholder_token(claims: &Value) -> String {
    let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let header = json!({ "alg": "none", "typ": "JWT" });
    let signature = URL_SAFE_NO_PAD.encode(PLACEHOLDER);
    format!("{}.{}.{signature}", part(&header), part(claims))
}

fn claims(token: &str) -> Option<Value> {
    let payload = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    serde_json::from_slice(&payload).ok()
}

/// What Codex keeps, as far as it matters here.
#[derive(Deserialize)]
struct CodexFile {
    auth_mode: Option<String>,
    #[serde(rename = "OPENAI_API_KEY")]
    key: Option<String>,
    tokens: Option<CodexTokens>,
    last_refresh: Option<Instant>,
}

#[derive(Deserialize)]
struct CodexTokens {
    id_token: String,
    access_token: String,
    account_id: Option<String>,
}

impl CodexFile {
    fn key(&self) -> Option<&str> {
        let is_chosen = self
            .auth_mode
            .as_deref()
            .is_none_or(|mode| mode == "apikey");
        self.key.as_deref().filter(|_| is_chosen)
    }

    fn tokens(&self) -> Option<&CodexTokens> {
        let is_chosen = self
            .auth_mode
            .as_deref()
            .is_none_or(|mode| mode == "chatgpt");
        self.tokens.as_ref().filter(|_| is_chosen)
    }
}

fn codex_file(folder: &Path) -> Result<CodexFile, LoginError> {
    let name = Harness::Codex.name();
    let text = read(Harness::Codex, &folder.join(CODEX_FILE))?;
    let text = text.ok_or(LoginError::NotSignedIn(name))?;
    serde_json::from_str(&text).map_err(|_| LoginError::Unreadable(name))
}

fn codex_login(file: &CodexFile) -> Result<StoredLogin, LoginError> {
    /// How long Codex uses a token that does not say when it ends.
    const USUAL_LIFE: Duration = Duration::from_secs(8 * 24 * 60 * 60);

    if let Some(key) = file.key() {
        let address = address_of(&OPENAI);
        return Ok(StoredLogin::bearer(&address, UNREAD_VARIABLE, key, None));
    }

    let Some(tokens) = file.tokens() else {
        return Err(LoginError::NotSupported(Harness::Codex.name()));
    };
    let ends_at = claims(&tokens.access_token).and_then(|claims| claims["exp"].as_u64());
    let ends_at = ends_at
        .map(|seconds| seconds.saturating_mul(1000))
        .or_else(|| {
            let renewed = u64::try_from(file.last_refresh?.as_millisecond()).ok()?;
            Some(renewed + USUAL_LIFE.as_millis() as u64)
        });
    Ok(StoredLogin::bearer(
        "https://chatgpt.com",
        UNREAD_VARIABLE,
        &tokens.access_token,
        ends_at,
    ))
}

/// Codex sends the account's ID itself, and offers models by the plan.
fn codex_placeholder(file: &CodexFile) -> Value {
    let Some(tokens) = file.tokens().filter(|_| file.key().is_none()) else {
        return json!({ "auth_mode": "apikey", "OPENAI_API_KEY": PLACEHOLDER });
    };
    let real = claims(&tokens.id_token).unwrap_or_default();
    let kept: BTreeMap<_, _> = [
        "chatgpt_plan_type",
        "chatgpt_account_id",
        "chatgpt_account_is_fedramp",
    ]
    .into_iter()
    .filter_map(|name| Some((name, real[CODEX_CLAIMS].get(name)?)))
    .collect();
    let token = placeholder_token(&json!({
        "email": "account@example.com",
        "exp": FAR_AWAY,
        CODEX_CLAIMS: kept,
    }));
    json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": token,
            "access_token": token,
            "refresh_token": PLACEHOLDER,
            "account_id": tokens.account_id,
        },
        "last_refresh": Instant::now().to_string(),
    })
}

async fn renew_codex(spec: &Spec) -> Result<(), LoginError> {
    let program = spec.harness.find_program(spec.program.as_deref())?;
    let (program, arguments, environment) = launch(spec, &program, &["cli", "app-server"])?;
    let mut process = Command::new(program)
        .args(arguments)
        .current_dir(&spec.folder)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let _group = ProcessGroup::of(&process);
    let (Some(mut input), Some(output)) = (process.stdin.take(), process.stdout.take()) else {
        return Err(LoginError::NotRenewed(spec.harness.name()));
    };
    let mut output = BufReader::new(output).lines();
    let about_us = json!({ "clientInfo": { "name": "mycelium", "version": "1" } });
    let conversation = async {
        for (method, params, patience) in [
            ("initialize", about_us, START_PATIENCE),
            (
                "account/read",
                json!({ "refreshToken": true }),
                RENEWAL_PATIENCE,
            ),
        ] {
            let request = wire::request(method, method, &params)?;
            input.write_all(request.as_str().as_bytes()).await?;
            input.write_all(b"\n").await?;
            let answered = async {
                while let Some(line) = output.next_line().await? {
                    let answer = serde_json::from_str::<Envelope>(&line).ok();
                    let id = answer.filter(|it| it.method.is_none()).and_then(|it| it.id);
                    if id.and_then(|id| id.read::<String>().ok()).as_deref() == Some(method) {
                        break;
                    }
                }

                io::Result::Ok(())
            };
            timeout(patience, answered).await??;

            if method == "initialize" {
                let started = wire::notification("initialized", &json!({}))?;
                input.write_all(started.as_str().as_bytes()).await?;
                input.write_all(b"\n").await?;
            }
        }

        io::Result::Ok(())
    };
    let renewed = conversation.await;
    renewed.map_err(|_| LoginError::NotRenewed(spec.harness.name()))
}

/// The key, if Vibe uses one and not its sign-in with a page.
fn vibe_key(folder: &Path) -> Result<Option<String>, LoginError> {
    let choice = read(Harness::Vibe, &folder.join(VIBE_CHOICE_FILE))?.unwrap_or_default();
    let choice: Value = serde_json::from_str(&choice).unwrap_or_default();
    if choice["mechanism"] != "api_key" && vibe_tokens(folder)?.is_some() {
        return Ok(None);
    }

    vibe_kept_key(folder)
}

/// The key in Vibe's file, also if Vibe does not use it.
fn vibe_kept_key(folder: &Path) -> Result<Option<String>, LoginError> {
    let file = read(Harness::Vibe, &folder.join(VIBE_KEY_FILE))?.unwrap_or_default();
    let key = file.lines().rev().find_map(|line| {
        let line = line.trim();
        let line = line.strip_prefix("export ").unwrap_or(line);
        let (name, value) = line.split_once('=')?;
        (name.trim() == VIBE_KEY_VARIABLE)
            .then(|| value.trim().trim_matches(['\'', '"']).to_owned())
    });
    Ok(key.filter(|key| !key.is_empty()))
}

fn vibe_choice(is_key: bool) -> Value {
    let mechanism = if is_key { "api_key" } else { "oidc" };
    json!({ "version": 1, "mechanism": mechanism, "source": "explicit" })
}

/// The newer of the logins that Vibe's file can hold.
fn vibe_tokens(folder: &Path) -> Result<Option<Value>, LoginError> {
    let unreadable = LoginError::Unreadable(Harness::Vibe.name());
    let Some(text) = read(Harness::Vibe, &folder.join(VIBE_TOKEN_FILE))? else {
        return Ok(None);
    };
    let Ok(file) = serde_json::from_str::<Value>(&text) else {
        return Err(unreadable);
    };
    let logins = VIBE_ENTRIES.iter().rev().filter_map(|name| {
        let login = file["entries"][name].as_str()?;
        serde_json::from_str::<Value>(login).ok()
    });
    let newest =
        logins.max_by_key(|login| login["id_token_expires_at"].as_f64().map(|it| it as u64));
    Ok(newest)
}

/// Vibe sends its ID token. It renews both tokens when the first of them ends.
fn vibe_login(tokens: &Value) -> Result<StoredLogin, LoginError> {
    let token = tokens["id_token"].as_str();
    let token = token.ok_or(LoginError::Unreadable(Harness::Vibe.name()))?;
    let ends = ["id_token_expires_at", "expires_at"].map(|name| tokens[name].as_f64());
    let ends_at = ends.into_iter().flatten().map(|it| (it * 1000.0) as u64);
    Ok(StoredLogin::bearer(
        &address_of(&MISTRAL),
        UNREAD_VARIABLE,
        token,
        ends_at.min(),
    ))
}

fn vibe_placeholder(tokens: &Value) -> Value {
    let token = placeholder_token(&json!({ "exp": FAR_AWAY }));
    let mut login = json!({
        "version": 1,
        "access_token": token,
        "refresh_token": null,
        "id_token": token,
        "expires_at": FAR_AWAY,
        "id_token_expires_at": FAR_AWAY,
    });
    for name in [
        "issuer",
        "client_id",
        "audience",
        "subject",
        "tenant",
        "session_id",
    ] {
        login[name] = tokens[name].clone();
    }

    json!({ "version": 1, "entries": { VIBE_ENTRIES[0]: login.to_string() } })
}

pub(crate) fn read_from_opencode(id: &str) -> Option<&'static Provider> {
    READ_FROM_OPENCODE
        .into_iter()
        .find(|provider| provider.id == id)
}

struct OpenCodeCredential {
    id: String,
    provider: String,
    value: Value,
}

impl OpenCodeCredential {
    fn is_chatgpt(&self) -> bool {
        self.provider == OPENAI.id && self.value["methodID"] == OPENCODE_CHATGPT
    }
}

/// The credential that OpenCode uses for each provider, from its own database. `None` if
/// there is no database of OpenCode 2.
fn opencode_credentials(folder: &Path) -> Result<Option<Vec<OpenCodeCredential>>, LoginError> {
    let Some(file) = opencode_databases(folder)?.pop() else {
        return Ok(None);
    };
    let read = |file: &Path, access: OpenFlags| -> rusqlite::Result<_> {
        let database = opencode_open(file, access)?;
        if !database.table_exists(None, "credential")? {
            return Ok(None);
        }

        let mut found = Vec::new();
        for provider in READ_FROM_OPENCODE {
            let query = "SELECT id, substr(value, 1, ?2) FROM credential WHERE integration_id = ?1 \
                         ORDER BY active DESC, time_created DESC, id DESC LIMIT 1";
            let row = database.query_row(query, (provider.id, LONGEST_LOGIN as i64), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            });
            if let Some((id, value)) = row.optional()? {
                found.push(OpenCodeCredential {
                    id,
                    provider: provider.id.to_owned(),
                    value: serde_json::from_str(&value).unwrap_or_default(),
                });
            }
        }

        Ok(Some(found))
    };
    let access = OpenFlags::SQLITE_OPEN_READ_ONLY;
    let found = match read(&file, access) {
        Err(SqlError::SqliteFailure(failure, _))
            if matches!(failure.code, ErrorCode::ReadOnly | ErrorCode::CannotOpen)
                && !has_open_changes(&file)? =>
        {
            read(&unchanging(&file), access | OpenFlags::SQLITE_OPEN_URI)
        }
        found => found,
    };
    found.map_err(opencode_problem)
}

/// Leaves out SQLite's own words, which can repeat what the database holds.
fn opencode_problem(error: SqlError) -> LoginError {
    match error {
        SqlError::SqliteFailure(failure, _)
            if !matches!(
                failure.code,
                ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt
            ) =>
        {
            let problem = format!("OpenCode's logins could not be opened: {:?}", failure.code);
            LoginError::Io(io::Error::other(problem))
        }
        _ => LoginError::Unreadable(Harness::OpenCode.name()),
    }
}

/// OpenCode 2 takes these over when it makes its database.
fn opencode_old_credentials(folder: &Path) -> Result<Vec<OpenCodeCredential>, LoginError> {
    let Some(text) = read(Harness::OpenCode, &folder.join(OPENCODE_OLD_FILE))? else {
        return Ok(Vec::new());
    };
    let unreadable = LoginError::Unreadable(Harness::OpenCode.name());
    let file: Value = serde_json::from_str(&text).map_err(|_| unreadable)?;
    let found = READ_FROM_OPENCODE.iter().filter_map(|provider| {
        let mut value = file.get(provider.id)?.clone();
        if value["type"] == "api" {
            value["type"] = json!("key");
        }

        Some(OpenCodeCredential {
            id: format!("cred_moved_{}", provider.id),
            provider: provider.id.to_owned(),
            value,
        })
    });
    Ok(found.collect())
}

/// The one that was changed last is the last. Some builds of OpenCode put their name into
/// the file's name.
pub(crate) fn opencode_databases(folder: &Path) -> Result<Vec<PathBuf>, LoginError> {
    let unreadable = || LoginError::Unreadable(Harness::OpenCode.name());
    let place = folder.join(OPENCODE_FOLDER);
    match found(&place)? {
        None => return Ok(Vec::new()),
        Some(place) if !place.is_dir() => return Err(unreadable()),
        Some(_) => {}
    }

    let mut databases = Vec::new();
    for file in fs::read_dir(place.canonicalize()?)? {
        let file = file?.path();
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        if !name.starts_with("opencode") || !name.ends_with(".db") {
            continue;
        }

        for ending in ["", "-wal", "-shm", "-journal"] {
            let part = found(&beside(&file, ending))?;
            if part.is_some_and(|part| !part.is_file()) {
                return Err(unreadable());
            }
        }

        databases.push((fs::symlink_metadata(&file)?.modified()?, file));
    }

    databases.sort();
    Ok(databases.into_iter().map(|(_, file)| file).collect())
}

fn beside(database: &Path, ending: &str) -> PathBuf {
    let mut file = database.as_os_str().to_owned();
    file.push(ending);
    file.into()
}

fn has_open_changes(database: &Path) -> io::Result<bool> {
    let changes = found(&beside(database, "-wal"))?;
    Ok(changes.is_some_and(|changes| changes.len() > 0))
}

/// A name with which SQLite makes no file beside the database, which it cannot do in a
/// read-only folder. It then misses open changes.
fn unchanging(database: &Path) -> PathBuf {
    let mut name = "file:".to_owned();
    for byte in database.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._".contains(byte) {
            name.push(char::from(*byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }

    name.push_str("?immutable=1");
    name.into()
}

fn opencode_open(file: &Path, access: OpenFlags) -> rusqlite::Result<Connection> {
    let safely = OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let database = Connection::open_with_flags(file, access | safely)?;
    database.busy_timeout(Duration::from_secs(5))?;
    Ok(database)
}

/// Removes all logins and leaves no trace of them in the files.
fn opencode_forget(folder: &Path) -> Result<(), LoginError> {
    let forget = |file: PathBuf| -> rusqlite::Result<()> {
        let database = opencode_open(&file, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        database.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA secure_delete = ON;")?;
        for table in OPENCODE_LOGINS {
            if database.table_exists(None, table)? {
                database.execute(&format!("DELETE FROM {table}"), [])?;
            }
        }

        database.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
    };
    let mut files = opencode_databases(folder)?.into_iter();
    let forgotten = files.try_for_each(forget);
    forgotten.map_err(opencode_problem)
}

fn opencode_remove_databases(folder: &Path) -> io::Result<()> {
    let folder = folder.join(OPENCODE_FOLDER);
    for file in fs::read_dir(&folder)? {
        let name = file?.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("opencode") && name.contains(".db") {
            remove(&folder, &[&*name])?;
        }
    }

    Ok(())
}

/// OpenCode leaves out what has the ID of a login that it has already.
async fn opencode_import(spec: &Spec, logins: &Value) -> Result<bool, LoginError> {
    let program = spec.harness.find_program(spec.program.as_deref())?;
    let arguments = ["auth", "import", "--standalone"];
    let input = logins.to_string();
    let imported = run(spec, &program, &arguments, input.as_bytes()).await?;
    Ok(imported.has_succeeded)
}

fn opencode_login(credential: &OpenCodeCredential) -> Option<StoredLogin> {
    let provider = read_from_opencode(&credential.provider)?;
    let value = &credential.value;
    if credential.is_chatgpt() {
        let ends_at = value["expires"].as_u64().filter(|ends_at| *ends_at > 0);
        let token = value["access"].as_str()?;
        let address = address_of(provider);
        return Some(StoredLogin::bearer(
            &address,
            UNREAD_VARIABLE,
            token,
            ends_at,
        ));
    }

    let key = value["key"].as_str().filter(|_| value["type"] == "key")?;
    Some(StoredLogin {
        use_it: ProviderLogin {
            address: address_of(provider),
            header: provider.key.header(),
            format: provider.key.format(),
            variable: provider.key_variable?,
        },
        token: Token {
            secret: Secret::new(key),
            ends_at: None,
        },
    })
}

/// An end of 0 means to OpenCode that nobody knows it, so it does not renew the token.
fn opencode_placeholder(credential: &OpenCodeCredential) -> Value {
    let mut login = opencode_without_settings(credential);
    login["value"]["access"] = json!(PLACEHOLDER);
    login["value"]["refresh"] = json!(PLACEHOLDER);
    login["value"]["expires"] = json!(0);
    login
}

/// In the form that OpenCode imports. What else a login holds can change its provider's
/// settings.
fn opencode_without_settings(credential: &OpenCodeCredential) -> Value {
    let real = &credential.value;
    let value = if credential.is_chatgpt() {
        json!({
            "type": "oauth",
            "methodID": OPENCODE_CHATGPT,
            "access": real["access"],
            "refresh": real["refresh"],
            "expires": real["expires"],
            "metadata": {
                "clientID": real["metadata"]["clientID"],
                "scopes": real["metadata"]["scopes"],
            },
        })
    } else {
        json!({ "type": "key", "key": real["key"] })
    };
    json!({
        "id": credential.id,
        "integrationID": credential.provider,
        "label": "default",
        "active": true,
        "value": value,
    })
}
