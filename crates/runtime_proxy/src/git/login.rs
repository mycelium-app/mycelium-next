//! Whether a login reaches a repository, asked in the way that Git begins.

use std::time::Duration;

use hyper::{
    StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, LOCATION, USER_AGENT},
};
use reqwest::{Client, Url};
use runtime_proxy::messages::git::{Direction, TryLogin};
use tokio::time::timeout;

use super::{authority, forge::ForgeError, request::basic};

const LIST: &str = "/info/refs";
/// Git waits meanwhile, and a server that is slow may have to be asked about several logins.
const TRY_TIME: Duration = Duration::from_secs(10);

/// Sends the login to its own server and nowhere else. A repository that the login does not
/// reach is [`ForgeError::LoginRefused`], in whatever way the server says so.
pub async fn try_out(client: &Client, asked: &TryLogin) -> Result<(), ForgeError> {
    let server = authority::https(&asked.login.address)?;
    let service = match asked.direction {
        Direction::Fetch => "git-upload-pack",
        Direction::Push => "git-receive-pack",
    };
    let mut address = server.clone();
    address.set_path(&format!("/{}.git{LIST}", asked.repository));
    address.set_query(Some(&format!("service={service}")));
    let mut login =
        HeaderValue::from_str(&basic(&asked.login.token)).map_err(|_| ForgeError::Token)?;
    login.set_sensitive(true);
    let request = client
        .get(address)
        .header(AUTHORIZATION, login)
        .header(USER_AGENT, "git/2.0 (mycelium-runtime)");
    let Ok(Ok(reply)) = timeout(TRY_TIME, request.send()).await else {
        return Err(ForgeError::Unreachable);
    };
    let status = reply.status();
    let header = |name| reply.headers().get(name).and_then(|it| it.to_str().ok());
    let is_list = header(CONTENT_TYPE) == Some(&format!("application/x-{service}-advertisement"));
    let is_renamed = header(LOCATION).is_some_and(|to| leads_to_another_name(&server, to));
    if (status.is_success() && is_list) || (status.is_redirection() && is_renamed) {
        return Ok(());
    }

    let is_refusal = matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    );
    let asks_to_sign_in = status.is_success() || status.is_redirection();
    if is_refusal || asks_to_sign_in {
        return Err(ForgeError::LoginRefused);
    }

    Err(ForgeError::Status(status.as_u16()))
}

/// A server that sends Git on to the new name of a repository has accepted the login. One
/// that wants a person to sign in sends it elsewhere.
fn leads_to_another_name(server: &Url, to: &str) -> bool {
    server
        .join(to)
        .is_ok_and(|to| to.origin() == server.origin() && to.path().ends_with(LIST))
}
