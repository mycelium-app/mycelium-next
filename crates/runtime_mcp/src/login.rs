use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationRequest, AuthorizationSession,
    CredentialRefreshGuard, CredentialStore, InMemoryCredentialStore, OAuthClientConfig,
    StoredCredentials,
};
use runtime_protocol::{
    id::McpServerId,
    mcp::{Answer, HttpServer, Question, RegisteredClient, Secret},
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OwnedMutexGuard};
use url::Url;

use crate::{
    address,
    error_text::describe,
    link::{Asked, Link},
};

const CLIENT_NAME: &str = "Mycelium Runtime";
const SIGN_IN_LASTS: Duration = Duration::from_secs(30 * 60);

/// What the ledger keeps for a signed-in server, as one secret.
#[derive(Clone, Serialize, Deserialize)]
struct Login {
    credentials: StoredCredentials,
    client_secret: Option<String>,
    return_address: String,
    /// Where the MCP server is, if that was saved. Otherwise it is what the
    /// person entered.
    address: Option<String>,
}

impl Login {
    /// Whether a connection that uses this one can carry on with `other`.
    fn can_become(&self, other: &Self) -> bool {
        self.address == other.address
            && self.credentials.client_id == other.credentials.client_id
            && self.client_secret == other.client_secret
    }
}

/// What [`LoginStore::adopt`] found.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Adopted {
    Nothing,
    /// The connection in use carries on with it.
    Refreshed,
    /// It needs a new connection.
    OtherLogin,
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
}

/// The right to change the login in the ledger, for as long as it is kept.
pub struct LoginLock {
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
        };
        Self {
            server,
            address,
            link,
            held: Arc::new(Mutex::new(held)),
            turn: Arc::default(),
        }
    }

    /// Takes over what the ledger holds now.
    pub async fn adopt(&self, saved: Option<Secret>) -> Adopted {
        let mut held = self.held.lock().await;
        if held.in_ledger == saved {
            return Adopted::Nothing;
        }

        let login = saved.as_ref().and_then(read_login);
        let can_carry_on = match (&held.login, &login) {
            (Some(old), Some(new)) => old.can_become(new),
            _ => false,
        };
        held.login = login;
        held.in_ledger = saved;
        held.unsaved = false;
        if can_carry_on {
            Adopted::Refreshed
        } else {
            Adopted::OtherLogin
        }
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
        let Answer::LoginLocked { login } = answer else {
            return Err(not_answered("the login could not be changed", answer));
        };
        self.adopt(login).await;
        let mut held = self.held.lock().await;
        if held.unsaved {
            self.save_held(&mut held).await?;
        }

        Ok(LoginLock {
            _asked: asked,
            _turn: turn,
        })
    }

    /// Needs the [`LoginLock`].
    async fn replace(&self, login: Login) -> Result<(), AuthError> {
        let mut held = self.held.lock().await;
        held.login = Some(login);
        held.unsaved = true;
        self.save_held(&mut held).await
    }

    async fn save_held(&self, held: &mut Held) -> Result<(), AuthError> {
        let text = serde_json::to_string(&held.login)
            .map_err(|error| AuthError::CredentialStoreError(error.to_string()))?;
        let secret = Secret::new(text);
        let question = Question::SaveLogin {
            server: self.server,
            login: secret.clone(),
        };
        match self.link.ask(question).await {
            Answer::LoginSaved => {
                held.in_ledger = Some(secret);
                held.unsaved = false;
                Ok(())
            }
            answer => Err(not_answered("the login could not be saved", answer)),
        }
    }

    fn is_for(&self, login: &Login, address: &Url) -> bool {
        let saved = login.address.as_deref();
        let place = saved.unwrap_or_else(|| self.address.expose());
        Url::parse(place).is_ok_and(|place| place == *address)
    }

    /// A manager that signs requests to `address` with this login, or with none
    /// if there is none for it.
    pub async fn manager(
        &self,
        address: &Url,
        settings: &HttpServer,
    ) -> Result<AuthorizationManager, AuthError> {
        let mut manager = new_manager(address, settings.allow_private_addresses).await?;
        manager.set_credential_store(LoginAt {
            store: self.clone(),
            address: address.clone(),
        });
        let usable = manager.initialize_from_store().await?;
        let held = self.held.lock().await;
        let login = held.login.as_ref();
        if let Some(login) = login.filter(|login| usable && self.is_for(login, address)) {
            let mut client =
                OAuthClientConfig::new(&login.credentials.client_id, &login.return_address);
            client.client_secret = login.client_secret.clone();
            manager.configure_client(client)?;
        }

        drop(held);
        Ok(manager)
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
        login.credentials = credentials;
        held.unsaved = true;
        self.store.save_held(&mut held).await
    }

    /// The ledger keeps its copy until the person signs in again.
    async fn clear(&self) -> Result<(), AuthError> {
        let mut held = self.store.held.lock().await;
        held.login
            .take_if(|login| self.store.is_for(login, &self.address));
        Ok(())
    }

    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        let lock = self.store.lock().await?;
        Ok(Some(CredentialRefreshGuard::new(lock)))
    }
}

fn read_login(secret: &Secret) -> Option<Login> {
    serde_json::from_str(secret.expose()).ok()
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

/// A sign-in that waits for the person to come back from the browser.
pub struct SignIn {
    session: AuthorizationSession,
    received: InMemoryCredentialStore,
    client_secret: Option<String>,
    return_address: String,
    server_address: Url,
    started: Instant,
}

#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    #[error("{0}")]
    Address(#[from] address::AddressError),
    #[error("This server does not use a sign-in: it has a token or environment variables")]
    NotUsed,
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

impl SignIn {
    /// Finds the sign-in service and prepares the address to open.
    pub async fn start(
        address: Url,
        settings: &HttpServer,
        store: &LoginStore,
        challenge: Option<&str>,
        return_address: String,
        more_permissions: Vec<String>,
    ) -> Result<Self, SignInError> {
        check_return_address(&return_address)?;
        let received = InMemoryCredentialStore::new();
        let mut manager = new_manager(&address, settings.allow_private_addresses).await?;
        manager.set_credential_store(received.clone());
        let found = manager.resolve_metadata_from_challenge(challenge).await?;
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
        let client = match &settings.client {
            Some(client) => client.clone(),
            None => register(&mut manager, &return_address, &permissions).await?,
        };
        let client_secret = client
            .client_secret
            .map(|secret| secret.expose().to_owned());
        let mut request = AuthorizationRequest::new(&return_address)
            .with_scopes(permissions)
            .with_initial_scope_selection()
            .with_preregistered_client(client.client_id);
        request.client_secret = client_secret.clone();
        let session = AuthorizationSession::new(manager, request)
            .await
            .map_err(|(_, error)| error)?;
        let opens_in_browser =
            Url::parse(&session.auth_url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"));
        if !opens_in_browser {
            return Err(SignInError::SignInPage);
        }

        Ok(Self {
            session,
            received,
            client_secret,
            return_address,
            server_address: address,
            started: Instant::now(),
        })
    }

    pub fn address(&self) -> &str {
        &self.session.auth_url
    }

    /// Exchanges what the browser came back with for a login, and saves it.
    pub async fn finish(
        &self,
        returned_to: &Secret,
        store: &LoginStore,
    ) -> Result<(), SignInError> {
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

        let _lock = store.lock().await?;
        self.session.handle_callback_url(returned).await?;
        let credentials = self
            .received
            .load()
            .await?
            .ok_or(AuthError::AuthorizationRequired)?;
        store
            .replace(Login {
                credentials,
                client_secret: self.client_secret.clone(),
                return_address: self.return_address.clone(),
                address: Some(self.server_address.to_string()),
            })
            .await?;
        Ok(())
    }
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
