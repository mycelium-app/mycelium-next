use std::{
    sync::{Arc, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use http::{StatusCode, header};
use reqwest::redirect;
use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationMetadata, AuthorizationRequest,
    AuthorizationSession, CredentialRefreshGuard, CredentialStore, InMemoryCredentialStore,
    OAuthClientConfig, StoredCredentials,
};
use runtime_protocol::{
    id::McpServerId,
    mcp::{
        Answer, EarlierLogin, HttpServer, Question, RegisteredClient, RemainingSignIn, Secret,
        SignInFor,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    sync::{Mutex, OwnedMutexGuard, watch},
    time::timeout,
};
use url::Url;

use crate::{
    address::{self, Audience},
    error_text::describe,
    extensions::{Declared, PersonOffer},
    link::{Asked, Link},
};

const CLIENT_NAME: &str = "Mycelium Runtime";
const SIGN_IN_LASTS: Duration = Duration::from_secs(30 * 60);
const ENDING_LASTS: Duration = Duration::from_secs(10);
/// The member of a token response with the token for the agents of all groups.
const NETWORK_TOKEN: &str = "network_token";
/// A server that refuses a refreshed token this soon does not take the sign-in any more.
/// Later, the token has run out like any other.
const NEW_TOKEN_IS_REFUSED_WITHIN: Duration = Duration::from_secs(60);

/// What the ledger keeps for a signed-in server, as one secret.
#[derive(Clone, Serialize, Deserialize)]
pub struct Login {
    /// For all groups, its access token is the network's: older versions send that one
    /// to the MCP address.
    credentials: StoredCredentials,
    client_secret: Option<String>,
    return_address: String,
    /// Where the MCP server is, if that was saved. Otherwise it is what the
    /// person entered.
    address: Option<String>,
    #[serde(default)]
    sign_in_for: Option<SignInFor>,
    #[serde(default)]
    person_token: Option<Secret>,
    #[serde(default)]
    revocation_endpoint: Option<String>,
    /// What the person had confirmed when signing in.
    #[serde(default)]
    allow_private_addresses: bool,
    #[serde(default)]
    pub person: Option<Declared>,
    /// When the access token came from a refresh, in seconds since 1970. `None` for the
    /// one of the sign-in itself.
    #[serde(default)]
    refreshed_at: Option<u64>,
}

impl Login {
    pub fn sign_in_for(&self) -> Option<SignInFor> {
        self.sign_in_for
    }

    /// `None` unless the sign-in is for all groups.
    pub fn network_token(&self) -> Option<Secret> {
        let is_for_network = self.sign_in_for == Some(SignInFor::Network);
        is_for_network.then(|| self.access_token()).flatten()
    }

    pub fn access_token(&self) -> Option<Secret> {
        self.token("access_token")
    }

    fn token(&self, name: &str) -> Option<Secret> {
        let response = serde_json::to_value(&self.credentials.token_response).ok()?;
        response[name].as_str().map(Secret::new)
    }

    fn secrets(&self) -> impl Iterator<Item = Secret> {
        let tokens = ["access_token", "refresh_token", NETWORK_TOKEN];
        let tokens = tokens.into_iter().filter_map(|name| self.token(name));
        let client_secret = self.client_secret.as_deref().map(Secret::new);
        tokens.chain(self.person_token.clone()).chain(client_secret)
    }

    /// As the ledger keeps it.
    pub fn to_secret(&self) -> Secret {
        Secret::new(serde_json::to_string(self).unwrap_or_default())
    }

    /// Whether a connection that uses this one can carry on with `other`.
    fn can_become(&self, other: &Self) -> bool {
        let is_for_network =
            [self.sign_in_for, other.sign_in_for].contains(&Some(SignInFor::Network));
        let is_same_sign_in = !is_for_network
            || (self.refreshes() && other.refreshes())
            || (self.sign_in_for == other.sign_in_for
                && self.network_token() == other.network_token());
        is_same_sign_in
            && self.address == other.address
            && self.credentials.client_id == other.credentials.client_id
            && self.client_secret == other.client_secret
    }

    /// Whether another access token can carry this sign-in on, because the server gives
    /// a new one for a refresh token.
    pub fn refreshes(&self) -> bool {
        self.sign_in_for == Some(SignInFor::Network)
            && self.person_token.is_none()
            && self.token("refresh_token").is_some()
    }

    fn was_just_refreshed(&self) -> bool {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.unwrap_or_default().as_secs();
        self.refreshed_at
            .is_some_and(|at| now.saturating_sub(at) < NEW_TOKEN_IS_REFUSED_WITHIN.as_secs())
    }

    /// Puts the network's token where the access token was, and keeps that one as the
    /// person's. Changes nothing and returns `false` if either is missing.
    fn take_both_tokens(&mut self) -> bool {
        let response = serde_json::to_value(&self.credentials.token_response);
        let Ok(Value::Object(mut response)) = response else {
            return false;
        };
        let token = |value: Option<Value>| match value {
            Some(Value::String(token)) if !token.is_empty() => Some(token),
            _ => None,
        };
        let network = token(response.remove(NETWORK_TOKEN));
        let person = token(response.remove("access_token"));
        let (Some(network), Some(person)) = (network, person) else {
            return false;
        };
        response.retain(|name, _| name == "token_type" || name == "scope");
        response.insert("access_token".to_owned(), network.into());
        let Ok(response) = serde_json::from_value(Value::Object(response)) else {
            return false;
        };

        self.credentials.token_response = Some(response);
        self.person_token = Some(Secret::new(person));
        true
    }
}

/// What the status of a server says about its login.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub sign_in_for: Option<SignInFor>,
    /// `None` also once it ended.
    pub person_token: Option<Secret>,
    /// The address of the MCP server that the login is for.
    pub signed_in_at: Option<String>,
    pub person: Option<Declared>,
}

impl Summary {
    fn of(held: &Held) -> Self {
        let login = held.login.as_ref();
        let person_token = login.and_then(|login| login.person_token.clone());
        Self {
            sign_in_for: login.and_then(|login| login.sign_in_for),
            person_token: person_token.filter(|token| held.ended.as_ref() != Some(token)),
            signed_in_at: login.and_then(|login| login.address.clone()),
            person: login.and_then(|login| login.person.clone()),
        }
    }
}

/// What [`LoginStore::adopt`] found.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Adopted {
    #[default]
    Nothing,
    /// The connection in use carries on with it.
    Refreshed,
    /// It needs a new connection.
    OtherLogin,
}

/// What a refresh after a 401 gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refreshed {
    /// A token to go on with.
    Token(Secret),
    /// The sign-in has ended: a person has to sign in again.
    Ended,
    /// It cannot be told yet.
    NotNow,
}

/// One server's login. The ledger holds it, and this is the copy in use.
#[derive(Clone)]
pub struct LoginStore {
    server: McpServerId,
    address: Secret,
    link: Arc<Link>,
    held: Arc<Mutex<Held>>,
    /// Lets one task at a time ask the server for the lock.
    turn: Arc<Mutex<()>>,
    summary: Arc<watch::Sender<Summary>>,
    /// Every token and secret of every login seen here, to keep them out of errors.
    secrets: Arc<std::sync::Mutex<Vec<Secret>>>,
}

/// The right to change the login in the ledger, for as long as it is kept.
pub struct LoginLock {
    /// The sign-ins still to be ended, as the ledger had them when the lock was given.
    pub earlier_logins: Vec<EarlierLogin>,
    _asked: Asked,
    _turn: OwnedMutexGuard<()>,
}

#[derive(Default)]
struct Held {
    /// As the ledger last had it, to tell a new login from a repeat of an old one.
    in_ledger: Option<Secret>,
    login: Option<Login>,
    /// The old login may no longer work, so this one is saved before it is used.
    unsaved: bool,
    /// A person's token that the server ended, until the ledger holds the login without it.
    ended: Option<Secret>,
    /// What taking over changed, until the server has acted on it.
    not_acted_on: Adopted,
}

impl Held {
    /// The ledger's login without the token that ended, if it still has that one.
    fn without_ended(&self) -> Option<Login> {
        let ended = self.ended.as_ref()?;
        let mut login = read_login(self.in_ledger.as_ref()?)?;
        let is_ended = login.sign_in_for == Some(SignInFor::Network)
            && login.person_token.as_ref() == Some(ended);
        is_ended.then(|| {
            login.person_token = None;
            login
        })
    }
}

impl LoginStore {
    pub fn new(
        server: McpServerId,
        address: Secret,
        link: Arc<Link>,
        saved: Option<Secret>,
    ) -> Self {
        let held = Held {
            login: saved.as_ref().and_then(read_login),
            in_ledger: saved,
            unsaved: false,
            ended: None,
            not_acted_on: Adopted::Nothing,
        };
        let summary = watch::Sender::new(Summary::of(&held));
        let secrets = held.login.iter().flat_map(Login::secrets).collect();
        Self {
            server,
            address,
            link,
            held: Arc::new(Mutex::new(held)),
            turn: Arc::default(),
            summary: Arc::new(summary),
            secrets: Arc::new(std::sync::Mutex::new(secrets)),
        }
    }

    /// Keeps what `login` holds secret out of errors from now on.
    pub fn remember(&self, login: &Login) {
        let mut secrets = self.secrets.lock().unwrap_or_else(PoisonError::into_inner);
        for secret in login.secrets() {
            if !secrets.contains(&secret) {
                secrets.push(secret);
            }
        }
    }

    /// What must not appear in a text that someone reads.
    pub fn secrets(&self) -> Vec<Secret> {
        let secrets = self.secrets.lock().unwrap_or_else(PoisonError::into_inner);
        secrets.clone()
    }

    pub fn changes(&self) -> watch::Receiver<Summary> {
        self.summary.subscribe()
    }

    fn tell(&self, held: &Held) {
        if let Some(login) = &held.login {
            self.remember(login);
        }

        let next = Summary::of(held);
        self.summary.send_if_modified(|summary| {
            let is_changed = *summary != next;
            *summary = next;
            is_changed
        });
    }

    pub fn summary(&self) -> Summary {
        self.summary.borrow().clone()
    }

    /// The login in use.
    pub async fn current(&self) -> Option<Login> {
        let held = self.held.lock().await;
        held.login.clone()
    }

    /// The login as the ledger holds it.
    pub async fn in_ledger(&self) -> Option<Secret> {
        let held = self.held.lock().await;
        held.in_ledger.clone()
    }

    /// Takes over what the ledger holds now.
    pub async fn adopt(&self, saved: Option<Secret>) -> Adopted {
        let mut held = self.held.lock().await;
        self.take_over(&mut held, saved);
        std::mem::take(&mut held.not_acted_on)
    }

    /// Whether another login came with a lock and nothing has connected with it yet.
    /// The caller does that now.
    pub async fn take_other_login(&self) -> bool {
        let mut held = self.held.lock().await;
        let is_other = held.not_acted_on == Adopted::OtherLogin;
        if is_other {
            held.not_acted_on = Adopted::Nothing;
        }

        is_other
    }

    fn take_over(&self, held: &mut Held, saved: Option<Secret>) {
        if held.in_ledger == saved {
            return;
        }

        let login = saved.as_ref().and_then(read_login);
        let can_carry_on = match (&held.login, &login) {
            (Some(old), Some(new)) => old.can_become(new),
            _ => false,
        };
        held.login = login;
        held.in_ledger = saved;
        held.unsaved = false;
        self.tell(held);
        let adopted = if can_carry_on {
            Adopted::Refreshed
        } else {
            Adopted::OtherLogin
        };
        held.not_acted_on = held.not_acted_on.max(adopted);
    }

    /// Whether a refused access token of the login in use can be replaced by a refresh.
    pub async fn refreshes(&self) -> bool {
        self.refreshing_token().await.is_some()
    }

    /// The access token of the login in use, if a refresh can replace it.
    async fn refreshing_token(&self) -> Option<Secret> {
        let held = self.held.lock().await;
        let login = held.login.as_ref().filter(|login| login.refreshes());
        login.and_then(Login::access_token)
    }

    /// What the login in use was made for.
    pub async fn sign_in_for(&self) -> Option<SignInFor> {
        let held = self.held.lock().await;
        held.login.as_ref()?.sign_in_for
    }

    /// Permissions the login already has.
    async fn granted(&self) -> Vec<String> {
        let held = self.held.lock().await;
        held.login
            .as_ref()
            .map(|login| login.credentials.granted_scopes.clone())
            .unwrap_or_default()
    }

    /// The address of the MCP server that the login is for.
    pub async fn signed_in_at(&self) -> Option<Url> {
        let held = self.held.lock().await;
        let login = held.login.as_ref()?;
        Url::parse(login.address.as_deref()?).ok()
    }

    /// Waits until nobody else changes the login, and takes over the newest one.
    /// If that is still ours and unsaved, saves it.
    pub async fn lock(&self) -> Result<LoginLock, AuthError> {
        let turn = Arc::clone(&self.turn).lock_owned().await;
        let question = Question::LockLogin {
            server: self.server,
            address: self.address.clone(),
        };
        let (answer, asked) = self.link.ask_and_hold(question).await;
        let Answer::LoginLocked {
            login,
            earlier_logins,
        } = answer
        else {
            return Err(not_answered("the login could not be changed", answer));
        };
        let mut held = self.held.lock().await;
        self.take_over(&mut held, login);
        if held.unsaved {
            self.save_held(&mut held).await?;
        }

        if let Some(login) = held.without_ended() {
            let saved = self.ask_to_save(Some(&login), false).await;
            match saved {
                Ok(secret) => {
                    held.in_ledger = Some(secret);
                    held.login = Some(login);
                    self.tell(&held);
                }
                Err(error) => eprintln!(
                    "runtime_mcp: the end of a sign-in was not saved: {}",
                    describe(&error)
                ),
            }
        }

        Ok(LoginLock {
            earlier_logins,
            _asked: asked,
            _turn: turn,
        })
    }

    /// Needs the [`LoginLock`]. Nothing changes unless the ledger takes the login.
    pub async fn replace(&self, login: &Login, is_new_sign_in: bool) -> Result<(), AuthError> {
        let mut held = self.held.lock().await;
        let secret = self.ask_to_save(Some(login), is_new_sign_in).await?;
        *held = Held {
            in_ledger: Some(secret),
            login: Some(login.clone()),
            unsaved: false,
            ended: None,
            not_acted_on: Adopted::Nothing,
        };
        self.tell(&held);
        Ok(())
    }

    /// Saves the login without this person's token, which the server ended, if it still
    /// has that one. It is not offered again from this moment.
    pub async fn end_person_token(&self, token: Secret) -> Result<(), AuthError> {
        let mut held = self.held.lock().await;
        let saved = held.in_ledger.as_ref().and_then(read_login);
        if saved.and_then(|login| login.person_token).as_ref() != Some(&token) {
            return Ok(());
        }

        held.ended = Some(token);
        self.tell(&held);
        drop(held);
        self.save_ended().await
    }

    /// Tries again to save the end of a token, if that did not work before.
    pub async fn save_ended(&self) -> Result<(), AuthError> {
        let is_pending = self.held.lock().await.without_ended().is_some();
        if is_pending {
            self.lock().await?;
        }

        Ok(())
    }

    /// Saves what the server declares now with the login, if that differs.
    pub async fn keep_declared(&self, person: Option<Declared>) -> Result<(), AuthError> {
        let is_saved =
            |login: &Option<Login>| login.as_ref().is_none_or(|login| login.person == person);
        let is_unchanged = is_saved(&self.held.lock().await.login);
        if is_unchanged {
            return Ok(());
        }

        let _lock = self.lock().await?;
        let mut held = self.held.lock().await;
        if is_saved(&held.login) {
            return Ok(());
        }

        let mut login = held.login.clone();
        if let Some(login) = &mut login {
            login.person = person;
        }

        let secret = self.ask_to_save(login.as_ref(), false).await?;
        held.login = login;
        held.in_ledger = Some(secret);
        self.tell(&held);
        Ok(())
    }

    async fn save_held(&self, held: &mut Held) -> Result<(), AuthError> {
        let secret = self.ask_to_save(held.login.as_ref(), false).await?;
        held.in_ledger = Some(secret);
        held.unsaved = false;
        Ok(())
    }

    async fn ask_to_save(
        &self,
        login: Option<&Login>,
        is_new_sign_in: bool,
    ) -> Result<Secret, AuthError> {
        let text = serde_json::to_string(&login)
            .map_err(|error| AuthError::CredentialStoreError(error.to_string()))?;
        let secret = Secret::new(text);
        let question = Question::SaveLogin {
            server: self.server,
            login: secret.clone(),
            is_new_sign_in,
        };
        match self.link.ask(question).await {
            Answer::LoginSaved => Ok(secret),
            answer => Err(not_answered("the login could not be saved", answer)),
        }
    }

    /// Drops the copy in use, once the ledger has forgotten the login.
    pub async fn forget(&self) {
        let mut held = self.held.lock().await;
        *held = Held::default();
        self.tell(&held);
    }

    fn is_for(&self, login: &Login, address: &Url) -> bool {
        let saved = login.address.as_deref();
        let place = saved.unwrap_or_else(|| self.address.expose());
        Url::parse(place).is_ok_and(|place| place == *address)
    }

    /// A manager that signs requests to `address` with this login, or with none
    /// if there is none for it. An error if the server does not name the sign-in
    /// service that the login is from. Also the network's token, if it goes with them.
    pub async fn manager(
        &self,
        address: &Url,
        settings: &HttpServer,
    ) -> Result<(AuthorizationManager, Option<Secret>), AuthError> {
        let mut manager = new_manager(address, settings.allow_private_addresses).await?;
        let login = self.current().await;
        let login = login.filter(|login| self.is_for(login, address));
        let issuer = login.and_then(|login| login.credentials.issuer);
        let made_up_endpoint = address.join("/token").map(String::from).ok();
        if let Some(issuer) = issuer.filter(|issuer| Some(issuer) != made_up_endpoint.as_ref()) {
            manager.set_expected_issuer(issuer)?;
        }

        manager.set_credential_store(LoginAt {
            store: self.clone(),
            address: address.clone(),
        });
        let usable = manager.initialize_from_store().await?;
        let held = self.held.lock().await;
        let login = held.login.as_ref();
        let login = login.filter(|login| usable && self.is_for(login, address));
        if let Some(login) = login {
            let mut client =
                OAuthClientConfig::new(&login.credentials.client_id, &login.return_address);
            client.client_secret = login.client_secret.clone();
            manager.configure_client(client)?;
        }

        let network_token = login.and_then(Login::network_token);
        drop(held);
        Ok((manager, network_token))
    }

    /// The access token for the next request, refreshed if it runs out soon. `None` if
    /// there is none that can be used. Needs a manager as for
    /// [`LoginStore::refresh_after`].
    pub async fn token_to_send(
        &self,
        manager: &AuthorizationManager,
    ) -> Result<Option<Secret>, AuthError> {
        let before = self.refreshing_token().await;
        let error = match manager.get_access_token().await {
            Ok(token) => return Ok(Some(Secret::new(token))),
            Err(AuthError::AuthorizationRequired) => return Ok(None),
            Err(error) => error,
        };
        let now = self.refreshing_token().await;
        if now.is_some() && now != before {
            Ok(now)
        } else {
            Err(error)
        }
    }

    /// Asks for another access token after the server refused `refused`. A newer token
    /// that the ledger already holds is used instead, so that two nodes do not refresh
    /// one sign-in at once. The sign-in has ended if `refused` came from a refresh just
    /// now, on any node. Needs a manager of [`LoginStore::manager`], which takes the lock
    /// by itself.
    pub async fn refresh_after(
        &self,
        refused: &Secret,
        manager: &AuthorizationManager,
    ) -> Refreshed {
        let locked = self.lock().await;
        if locked.is_err() {
            return Refreshed::NotNow;
        }

        // The manager takes the lock by itself while it refreshes.
        drop(locked);
        let Some(login) = self.current().await else {
            return Refreshed::Ended;
        };
        if !login.refreshes() {
            return Refreshed::Ended;
        }

        match login.access_token() {
            Some(token) if token != *refused => return Refreshed::Token(token),
            Some(_) if !login.was_just_refreshed() => {}
            _ => return Refreshed::Ended,
        }

        let refreshed = manager.refresh_token().await;
        match (refreshed, self.refreshing_token().await) {
            (_, Some(token)) if token != *refused => Refreshed::Token(token),
            (_, None)
            | (Ok(_), _)
            | (Err(AuthError::TokenRefreshRejected(_) | AuthError::AuthorizationRequired), _) => {
                Refreshed::Ended
            }
            (Err(_), _) => Refreshed::NotNow,
        }
    }
}

/// The login as one address may use it. One for another address does not exist
/// here, and is left alone.
struct LoginAt {
    store: LoginStore,
    address: Url,
}

#[async_trait]
impl CredentialStore for LoginAt {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        loop {
            let held = self.store.held.lock().await;
            if !held.unsaved {
                let login = held.login.as_ref();
                let login = login.filter(|login| self.store.is_for(login, &self.address));
                return Ok(login.map(|login| login.credentials.clone()));
            }

            drop(held);
            self.store.lock().await?;
        }
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let mut held = self.store.held.lock().await;
        let login = held.login.as_mut();
        let Some(login) = login.filter(|login| self.store.is_for(login, &self.address)) else {
            return Err(AuthError::AuthorizationRequired);
        };
        login.refreshed_at = credentials.token_received_at;
        login.credentials = credentials;
        self.store.tell(&held);
        held.unsaved = true;
        self.store.save_held(&mut held).await
    }

    /// The login stays until a person signs in again or out. Without it nothing connects.
    async fn clear(&self) -> Result<(), AuthError> {
        Err(AuthError::AuthorizationRequired)
    }

    /// An error if another node refreshed the sign-in while this one waited: a server
    /// can end that node's token when a second refresh follows it.
    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        let before = self.store.refreshing_token().await;
        let lock = self.store.lock().await?;
        if before.is_some() && before != self.store.refreshing_token().await {
            let reason = "the sign-in has another token already".to_owned();
            return Err(AuthError::CredentialStoreError(reason));
        }

        Ok(Some(CredentialRefreshGuard::new(lock)))
    }
}

pub fn read_login(secret: &Secret) -> Option<Login> {
    serde_json::from_str(secret.expose()).ok()
}

/// Tries once to end a login of the server with these settings. Returns what a person
/// has to end there.
pub async fn end(login: &Login, settings: &HttpServer) -> Option<RemainingSignIn> {
    end_at(login, &settings.address, settings).await
}

/// [`end`] for a login as the ledger holds it. One that cannot be read remains.
pub async fn end_earlier(earlier: &EarlierLogin, settings: &HttpServer) -> Option<RemainingSignIn> {
    match read_login(&earlier.login) {
        Some(login) => end_at(&login, &earlier.address, settings).await,
        None => Some(remaining(earlier.address.expose(), None)),
    }
}

/// `address` is where the login is for, if it does not say.
async fn end_at(login: &Login, address: &Secret, settings: &HttpServer) -> Option<RemainingSignIn> {
    let place = login.address.as_deref();
    let place = place.unwrap_or_else(|| address.expose());
    let allow_private = login.allow_private_addresses || settings.allow_private_addresses;
    let ending = async {
        let endpoint = match &login.revocation_endpoint {
            Some(endpoint) => endpoint.clone(),
            None => find_revocation_endpoint(place, allow_private).await?,
        };
        revoke(login, &endpoint, allow_private).await.then_some(())
    };
    let ended = timeout(ENDING_LASTS, ending).await;

    (!matches!(ended, Ok(Some(())))).then(|| {
        let person = login.person.as_ref();
        remaining(place, person.and_then(|person| person.removed_at.clone()))
    })
}

/// For a login that was saved without one.
async fn find_revocation_endpoint(address: &str, allow_private: bool) -> Option<String> {
    let address = address::check(address, allow_private).await.ok()?;
    let manager = new_manager(&address, allow_private).await.ok()?;
    let found = manager.resolve_metadata_from_challenge(None).await.ok()?;
    revocation_endpoint(&found.metadata)
}

fn remaining(address: &str, removed_at: Option<String>) -> RemainingSignIn {
    let address = Url::parse(address);
    RemainingSignIn {
        origin: address
            .map(|address| address.origin().ascii_serialization())
            .unwrap_or_default(),
        removed_at,
    }
}

/// Whether the server accepted the revocation, as RFC 7009 describes it.
/// A refresh token goes first, since a server can end its access tokens with it.
async fn revoke(login: &Login, endpoint: &str, allow_private: bool) -> bool {
    let Ok(endpoint) = address::check(endpoint, allow_private).await else {
        return false;
    };
    let client = address::client_builder(&endpoint, allow_private, Audience::default())
        .redirect(redirect::Policy::none())
        .build();
    let Ok(client) = client else {
        return false;
    };
    let refresh = login.token("refresh_token");
    let access = login.person_token.clone().or_else(|| login.access_token());
    let refresh = refresh.map(|token| (token, "refresh_token"));
    let access = access.map(|token| (token, "access_token"));
    for (token, kind) in refresh.into_iter().chain(access) {
        let body = {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            form.append_pair("token", token.expose())
                .append_pair("token_type_hint", kind)
                .append_pair("client_id", &login.credentials.client_id);
            if let Some(secret) = &login.client_secret {
                form.append_pair("client_secret", secret);
            }

            form.finish()
        };
        let request = client
            .post(endpoint.clone())
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body);
        let answer = request.send().await;
        if answer.is_ok_and(|answer| answer.status() == StatusCode::OK) {
            return true;
        }
    }

    false
}

fn not_answered(what: &str, answer: Answer) -> AuthError {
    let reason = match answer {
        Answer::Failed(reason) => reason,
        _ => "Runtime gave an unexpected answer".to_owned(),
    };
    AuthError::CredentialStoreError(format!("{what}: {reason}"))
}

async fn new_manager(
    address: &Url,
    allow_private: bool,
) -> Result<AuthorizationManager, AuthError> {
    if allow_private {
        AuthorizationManager::new_allowing_private_addresses(address.clone()).await
    } else {
        AuthorizationManager::new(address.clone()).await
    }
}

/// Whom a sign-in is for.
pub enum SignInAs {
    /// All groups, with what the server says about that now.
    Network(Option<PersonOffer>),
    /// A sign-in for all groups of a router, which only mentions and its own accounts
    /// use. `machines` are the names that it may show.
    Router { machines: Vec<String> },
    /// One group, or `None` from an older window.
    Other(Option<SignInFor>),
}

/// A sign-in that waits for the person to come back from the browser.
pub struct SignIn {
    session: AuthorizationSession,
    received: InMemoryCredentialStore,
    client_secret: Option<String>,
    return_address: String,
    server_address: Url,
    started: Instant,
    sign_in_for: Option<SignInFor>,
    /// A router's sign-in, whose token response is kept whole, because it is refreshed.
    is_router: bool,
    revocation_endpoint: Option<String>,
    allow_private_addresses: bool,
    person: Option<Declared>,
}

#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    #[error("{0}")]
    Address(#[from] address::AddressError),
    #[error("This server does not use a sign-in: it has a token or environment variables")]
    NotUsed,
    #[error(
        "Runtime cannot sign in for all groups yet. Update Mycelium Runtime, or sign in for one group"
    )]
    NoNetworkKey,
    #[error("This server does not offer one sign-in for all groups. Sign in for one group instead")]
    NotForAllGroups,
    #[error(
        "Signing in did not work: the server did not give both of its tokens. Try again, or update the server"
    )]
    NoTokens,
    #[error(
        "Signing in did not work: the server did not give an access token. Try again, or update the server"
    )]
    NoAccessToken,
    #[error("This sign-in is over. Sign in again")]
    NoAttempt,
    #[error(
        "Runtime could not tell whether the sign-in was saved. Check in the server's settings whether you are signed in"
    )]
    MaybeSaved,
    #[error(
        "Signing in did not work: what the server answered could not be read. Try again, or update the server"
    )]
    UnreadableTokens,
    #[error(
        "Runtime could not end a sign-in and could not record that. Remove the connection at {0}"
    )]
    NotEnded(String),
    #[error("{0}. Runtime could not end this sign-in either: remove the connection at {1}")]
    AndNotEnded(String, String),
    #[error("Runtime cannot connect to this server. {0}")]
    NotConnected(String),
    #[error("The return address must be on the computer that runs the app, or start with https://")]
    ReturnAddress,
    #[error("This server does not let Runtime register itself")]
    NeedsClient,
    #[error("The server's sign-in page has an address that Runtime does not open")]
    SignInPage,
    #[error("Start signing in again: this attempt is too old")]
    Expired,
    #[error("The sign-in was refused: {0}")]
    Refused(String),
    #[error("Paste the whole address that the browser ended on, starting with {0}")]
    NotReturned(String),
    #[error("Signing in did not work: {}", describe(.0))]
    Failed(#[from] AuthError),
}

impl SignInError {
    /// For a sign-in that nothing else is wrong with.
    pub fn not_ended(remains: &RemainingSignIn) -> Self {
        Self::NotEnded(where_to_remove(remains))
    }

    /// `self`, about a sign-in that is also still at the server.
    pub fn and_not_ended(&self, remains: &RemainingSignIn) -> Self {
        Self::AndNotEnded(self.to_string(), where_to_remove(remains))
    }
}

fn where_to_remove(remains: &RemainingSignIn) -> String {
    match &remains.removed_at {
        Some(removed_at) => format!("{}, under {removed_at}", remains.origin),
        None => remains.origin.clone(),
    }
}

impl SignIn {
    /// Finds the sign-in service and prepares the address to open.
    pub async fn start(
        address: Url,
        settings: &HttpServer,
        store: &LoginStore,
        challenge: Option<&str>,
        return_address: String,
        more_permissions: Vec<String>,
        sign_in_as: SignInAs,
    ) -> Result<Self, SignInError> {
        check_return_address(&return_address)?;
        let (sign_in_for, for_network) = match sign_in_as {
            SignInAs::Network(offer) => {
                let network = settings.network.as_ref();
                let network = network.ok_or(SignInError::NoNetworkKey)?;
                let offer = offer.ok_or(SignInError::NotForAllGroups)?;
                (Some(SignInFor::Network), Some((network, Some(offer), None)))
            }
            SignInAs::Router { machines } => {
                let network = settings.network.as_ref();
                let network = network.ok_or(SignInError::NoNetworkKey)?;
                (
                    Some(SignInFor::Network),
                    Some((network, None, Some(machines))),
                )
            }
            SignInAs::Other(sign_in_for) => (sign_in_for, None),
        };
        let received = InMemoryCredentialStore::new();
        let mut manager = new_manager(&address, settings.allow_private_addresses).await?;
        manager.set_credential_store(received.clone());
        let found = manager.resolve_metadata_from_challenge(challenge).await?;
        let revocation_endpoint = revocation_endpoint(&found.metadata);
        manager.set_metadata(found.metadata);

        let permissions = if more_permissions.is_empty() {
            manager.select_initial_scopes(&[]).await
        } else {
            let mut all = store.granted().await;
            for permission in more_permissions {
                if !all.contains(&permission) {
                    all.push(permission);
                }
            }

            all
        };
        let described_client = for_network
            .as_ref()
            .and_then(|(_, offer, _)| offer.as_ref())
            .and_then(|offer| offer.client_id.clone());
        let client = match (&settings.client, described_client) {
            (Some(client), _) => client.clone(),
            (None, Some(client_id)) => RegisteredClient {
                client_id,
                client_secret: None,
            },
            (None, None) => register(&mut manager, &return_address, &permissions).await?,
        };
        let client_secret = client
            .client_secret
            .map(|secret| secret.expose().to_owned());
        let mut request = AuthorizationRequest::new(&return_address)
            .with_scopes(permissions)
            .with_initial_scope_selection()
            .with_preregistered_client(client.client_id);
        request.client_secret = client_secret.clone();
        let mut session = AuthorizationSession::new(manager, request)
            .await
            .map_err(|(_, error)| error)?;
        let opened = Url::parse(&session.auth_url).ok();
        let opened = opened.filter(|url| matches!(url.scheme(), "http" | "https"));
        let mut opened = opened.ok_or(SignInError::SignInPage)?;
        if let Some((network, _, machines)) = &for_network {
            {
                let mut parameters = opened.query_pairs_mut();
                parameters.append_pair("network", &network.network);
                match machines {
                    Some(machines) => {
                        let named = serde_json::to_string(machines).unwrap_or_default();
                        parameters.append_pair("machines", &named);
                    }
                    None => {
                        parameters.append_pair("public_key", &network.public_key);
                    }
                }
            }
            session.auth_url = opened.into();
        }

        let is_router = matches!(&for_network, Some((_, _, Some(_))));
        let person = for_network.and_then(|(_, offer, _)| offer);
        Ok(Self {
            session,
            received,
            client_secret,
            return_address,
            server_address: address,
            started: Instant::now(),
            sign_in_for,
            is_router,
            revocation_endpoint,
            allow_private_addresses: settings.allow_private_addresses,
            person: person.map(|offer| offer.declared),
        })
    }

    pub fn address(&self) -> &str {
        &self.session.auth_url
    }

    /// Says that a token response lacked what this sign-in needs, without repeating it.
    pub fn not_signed_in_error(&self) -> SignInError {
        match self.is_router {
            true => SignInError::NoAccessToken,
            false => SignInError::NoTokens,
        }
    }

    /// Exchanges what the browser came back with for a login, which is not saved yet.
    /// `Err` within the answer is one that lacks a token and has to be ended.
    pub async fn exchange(
        &self,
        returned_to: &Secret,
        store: &LoginStore,
    ) -> Result<(LoginLock, Result<Login, Login>), SignInError> {
        if self.started.elapsed() > SIGN_IN_LASTS {
            return Err(SignInError::Expired);
        }

        let returned = returned_to.expose().trim();
        let not_returned = || SignInError::NotReturned(self.return_address.clone());
        let url = Url::parse(returned).map_err(|_| not_returned())?;
        let mut place = url.clone();
        place.set_query(None);
        place.set_fragment(None);
        if Url::parse(&self.return_address) != Ok(place) {
            return Err(not_returned());
        }

        let value = |name: &str| {
            let mut pairs = url.query_pairs();
            pairs.find_map(|(key, value)| (key == name).then(|| value.into_owned()))
        };
        if let Some(error) = value("error") {
            return Err(SignInError::Refused(
                value("error_description").unwrap_or(error),
            ));
        }

        let lock = store.lock().await?;
        let is_for_network = self.sign_in_for == Some(SignInFor::Network);
        let exchanged = self.session.handle_callback_url(returned).await;
        if let Err(error) = exchanged {
            return Err(match error {
                AuthError::TokenExchangeFailed(_) if is_for_network => self.not_signed_in_error(),
                AuthError::TokenExchangeFailed(reason)
                    if !reason.starts_with("Server returned error response") =>
                {
                    SignInError::UnreadableTokens
                }
                error => error.into(),
            });
        }

        let credentials = self
            .received
            .load()
            .await?
            .ok_or(AuthError::AuthorizationRequired)?;
        let mut login = Login {
            credentials,
            client_secret: self.client_secret.clone(),
            return_address: self.return_address.clone(),
            address: Some(self.server_address.to_string()),
            sign_in_for: self.sign_in_for,
            person_token: None,
            revocation_endpoint: self.revocation_endpoint.clone(),
            allow_private_addresses: self.allow_private_addresses,
            person: self.person.clone(),
            refreshed_at: None,
        };
        store.remember(&login);
        let is_complete = match (is_for_network, self.is_router) {
            (true, true) => login.access_token().is_some(),
            (true, false) => login.take_both_tokens(),
            _ => true,
        };
        let login = if is_complete { Ok(login) } else { Err(login) };

        Ok((lock, login))
    }
}

/// Only one on the origin of the token endpoint counts.
fn revocation_endpoint(metadata: &AuthorizationMetadata) -> Option<String> {
    let endpoint = metadata.additional_fields.get("revocation_endpoint")?;
    let endpoint = Url::parse(endpoint.as_str()?).ok()?;
    let token_endpoint = Url::parse(&metadata.token_endpoint).ok()?;
    (endpoint.origin() == token_endpoint.origin()).then(|| endpoint.into())
}

async fn register(
    manager: &mut AuthorizationManager,
    return_address: &str,
    permissions: &[String],
) -> Result<RegisteredClient, SignInError> {
    let permissions: Vec<&str> = permissions.iter().map(String::as_str).collect();
    let registered = manager
        .register_client(CLIENT_NAME, return_address, &permissions)
        .await;
    match registered {
        Ok(client) => Ok(RegisteredClient {
            client_id: client.client_id,
            client_secret: client.client_secret.map(Secret::new),
        }),
        Err(AuthError::RegistrationFailed(reason)) if is_registration_closed(&reason) => {
            Err(SignInError::NeedsClient)
        }
        Err(error) => Err(error.into()),
    }
}

/// A server that is only out of order can still register Runtime later.
fn is_registration_closed(reason: &str) -> bool {
    reason == "Dynamic client registration not supported" || reason.starts_with("HTTP 4")
}

fn check_return_address(address: &str) -> Result<(), SignInError> {
    let url = Url::parse(address).map_err(|_| SignInError::ReturnAddress)?;
    let is_this_computer = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let allowed = url.scheme() == "https" || (url.scheme() == "http" && is_this_computer);
    if allowed && url.query().is_none() && url.fragment().is_none() {
        Ok(())
    } else {
        Err(SignInError::ReturnAddress)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::sync::mpsc;

    use super::*;

    fn login_with(person_token: &str) -> Secret {
        let login = json!({
            "credentials": {
                "client_id": "runtime",
                "token_response": { "access_token": "network", "token_type": "Bearer" },
            },
            "client_secret": null,
            "return_address": "http://127.0.0.1:4100/signed-in",
            "address": null,
            "sign_in_for": "network",
            "person_token": person_token,
        });
        Secret::new(login.to_string())
    }

    #[tokio::test]
    async fn the_end_of_an_old_token_leaves_a_newer_sign_in_alone() {
        let (out, mut messages) = mpsc::unbounded_channel();
        let link = Arc::new(Link::new(out));
        let address = Secret::new("https://notes.example.com/mcp");
        let saved = Some(login_with("new"));
        let store = LoginStore::new(McpServerId::generate(), address, link, saved);

        let ended = store.end_person_token(Secret::new("old")).await;

        assert!(ended.is_ok());
        assert_eq!(store.summary().person_token, Some(Secret::new("new")));
        assert!(messages.try_recv().is_err(), "nothing was asked");
    }
}
