use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    redirect,
};
use rmcp::transport::OAuthAddressPolicy;
use serde_json::Value;
use url::{Host, Position, Url};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REDIRECTS: usize = 5;
const LONGEST_DESCRIPTION: usize = 64 * 1024;
const LONGEST_PLAIN_WORD: usize = 12;
const HIDDEN: &str = "••••";

/// The address without anything that can be a key: `••••` for each value after `?`,
/// the path only if it consists of short plain words, and no login or fragment.
pub fn shown(address: &Url) -> Option<String> {
    let origin = address.origin();
    if !origin.is_tuple() {
        return None;
    }

    let mut shown = origin.ascii_serialization();
    let path = address.path();
    if path != "/" && path.split('/').all(is_plain_word) {
        shown.push_str(path);
    }

    if let Some(query) = address.query().filter(|query| !query.is_empty()) {
        let parts: Vec<String> = query.split('&').map(without_value).collect();
        shown.push('?');
        shown.push_str(&parts.join("&"));
    }

    Some(shown)
}

fn is_plain_word(part: &str) -> bool {
    part.len() <= LONGEST_PLAIN_WORD && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// A part that ends at its first `=` can be a key with padding, so it is hidden whole.
fn without_value(part: &str) -> String {
    match part.split_once('=') {
        Some((name, value)) if !value.trim_matches('=').is_empty() => format!("{name}={HIDDEN}"),
        _ => HIDDEN.to_owned(),
    }
}

/// Whom calls over one connection are signed for. `None` signs no calls.
#[derive(Clone, Default)]
pub struct Audience(Arc<Mutex<Option<Place>>>);

#[derive(Clone)]
struct Place {
    address: String,
    is_redirected: bool,
}

impl Audience {
    pub fn of_app(audience: String) -> Self {
        Self(Arc::new(Mutex::new(Some(Place {
            address: audience,
            is_redirected: false,
        }))))
    }

    /// The MCP address that requests go to.
    pub fn set(&self, address: &Url) {
        self.arrive_at(address, false);
    }

    fn arrive_at(&self, address: &Url, is_redirected: bool) {
        let address = address[..Position::AfterPath].trim_end_matches('/');
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Place {
            address: address.to_owned(),
            is_redirected,
        });
    }

    pub fn get(&self) -> Option<String> {
        self.place().map(|place| place.address)
    }

    /// Nothing tells when a server stops redirecting.
    pub fn may_be_outdated(&self) -> bool {
        self.place().is_some_and(|place| place.is_redirected)
    }

    fn place(&self) -> Option<Place> {
        let place = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        place.clone()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AddressError {
    #[error("The address is not valid. Enter one like https://mcp.example.com/mcp")]
    Invalid,
    #[error("The address must start with https:// unless the server is on a private network")]
    NotEncrypted,
    #[error("The address is on a private network. Confirm that before Runtime connects to it")]
    Private(String),
    #[error("Runtime never connects to this address, because it is reserved")]
    Reserved,
}

/// Reads an address a person typed, and refuses what they did not confirm.
///
/// A name can lead elsewhere a moment later, so [`http_client`] checks again.
pub async fn check(address: &str, allow_private: bool) -> Result<Url, AddressError> {
    let checked = check_as_written(address, allow_private);
    if allow_private || !matches!(checked, Ok(_) | Err(AddressError::NotEncrypted)) {
        return checked;
    }

    let url = Url::parse(address).map_err(|_| AddressError::Invalid)?;
    let name = url.host_str().ok_or(AddressError::Invalid)?;
    if let Ok(found) = tokio::net::lookup_host((name, 0)).await
        && is_only_private(url.scheme() == "https", found.map(|address| address.ip()))
    {
        return Err(AddressError::Private(name.to_owned()));
    }

    checked
}

/// Whether nothing but the person's confirmation is missing to connect.
fn is_only_private(is_encrypted: bool, found: impl Iterator<Item = IpAddr>) -> bool {
    let kinds: Vec<AddressKind> = found.map(AddressKind::of_ip).collect();
    let is_usable = is_encrypted && kinds.contains(&AddressKind::Public);
    !is_usable && kinds.contains(&AddressKind::Private)
}

/// The part of [`check`] that asks nobody. A client of [`client_builder`] still refuses
/// a name that leads to a private address.
pub fn check_as_written(address: &str, allow_private: bool) -> Result<Url, AddressError> {
    let url = Url::parse(address).map_err(|_| AddressError::Invalid)?;
    let host = url.host().ok_or(AddressError::Invalid)?.to_owned();
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() {
        return Err(AddressError::Invalid);
    }

    let may_be_private = match AddressKind::of(&host) {
        AddressKind::Reserved => return Err(AddressError::Reserved),
        AddressKind::Private if !allow_private => {
            return Err(AddressError::Private(host.to_string()));
        }
        AddressKind::Private => true,
        AddressKind::Name => allow_private,
        AddressKind::Public => false,
    };
    if url.scheme() == "http" && !may_be_private {
        return Err(AddressError::NotEncrypted);
    }

    Ok(url)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AddressKind {
    Public,
    Name,
    Private,
    Reserved,
}

impl AddressKind {
    fn of(host: &Host) -> Self {
        match host {
            Host::Domain(name) => {
                let name = name.trim_end_matches('.').to_ascii_lowercase();
                let is_this_machine = name == "localhost" || name.ends_with(".localhost");
                if is_this_machine {
                    Self::Private
                } else {
                    Self::Name
                }
            }
            Host::Ipv4(ip) => Self::of_ip(IpAddr::V4(*ip)),
            Host::Ipv6(ip) => Self::of_ip(IpAddr::V6(*ip)),
        }
    }

    fn of_ip(ip: IpAddr) -> Self {
        if policy_for_public().allows_resolved_ip(ip) {
            Self::Public
        } else if policy_for_this_machine().allows_resolved_ip(ip) {
            Self::Private
        } else {
            Self::Reserved
        }
    }
}

fn policy_for_public() -> OAuthAddressPolicy {
    policy_of_ip(Ipv4Addr::new(1, 1, 1, 1).into())
}

fn policy_for_this_machine() -> OAuthAddressPolicy {
    policy_of_ip(Ipv6Addr::LOCALHOST.into()).allowing_private_addresses()
}

fn policy_of_ip(ip: IpAddr) -> OAuthAddressPolicy {
    let mut url = Url::parse("http://localhost").expect("a constant address");
    url.set_ip_host(ip).expect("http addresses can hold an IP");
    OAuthAddressPolicy::new(&url)
}

/// A client that connects only to what `address` and the person allow, and
/// follows redirects only within the same origin. `audience` follows them too.
pub fn http_client(
    address: &Url,
    allow_private: bool,
    audience: Audience,
) -> reqwest::Result<reqwest::Client> {
    client_builder(address, allow_private, audience).build()
}

/// For a client with the limits of [`http_client`] and settings of its own.
pub fn client_builder(
    address: &Url,
    allow_private: bool,
    audience: Audience,
) -> reqwest::ClientBuilder {
    let origin = address.origin();
    let same_origin = redirect::Policy::custom(move |attempt| {
        let keeps_method = matches!(attempt.status().as_u16(), 307 | 308);
        if keeps_method
            && attempt.url().origin() == origin
            && attempt.previous().len() <= MAX_REDIRECTS
        {
            audience.arrive_at(attempt.url(), true);
            attempt.follow()
        } else {
            attempt.error("the server redirected to another address")
        }
    });
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .pool_max_idle_per_host(0)
        .redirect(same_origin)
        .dns_resolver(Arc::new(CheckedResolver::new(address, allow_private)))
}

/// Where the host of `address` says its MCP server is. An address on another
/// origin is ignored: the person did not enter it.
pub async fn named_by_host(client: &reqwest::Client, address: &Url) -> Option<Url> {
    let place = address.join("/.well-known/oauth-protected-resource").ok()?;
    let description = read_description(client, place).await?;
    let named = Url::parse(description["resource"].as_str()?).ok()?;
    let is_allowed = named.origin() == address.origin()
        && named.username().is_empty()
        && named.password().is_none();
    (is_allowed && named != *address).then_some(named)
}

/// What a host says about itself without a login. `None` if that is not JSON.
pub async fn read_description(client: &reqwest::Client, place: Url) -> Option<Value> {
    let mut response = client.get(place).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }

    let mut body = Vec::new();
    while let Some(part) = response.chunk().await.ok()? {
        body.extend_from_slice(&part);
        if body.len() > LONGEST_DESCRIPTION {
            return None;
        }
    }

    serde_json::from_slice(&body).ok()
}

#[derive(Clone, Copy)]
struct CheckedResolver {
    policy: OAuthAddressPolicy,
    is_encrypted: bool,
}

impl CheckedResolver {
    fn new(address: &Url, allow_private: bool) -> Self {
        let mut policy = OAuthAddressPolicy::new(address);
        if allow_private {
            policy = policy.allowing_private_addresses();
        }

        Self {
            policy,
            is_encrypted: address.scheme() == "https",
        }
    }

    /// Without encryption, only a private network is safe enough.
    fn allows(&self, ip: IpAddr) -> bool {
        let is_safe = self.is_encrypted || !policy_for_public().allows_resolved_ip(ip);
        is_safe && self.policy.allows_resolved_ip(ip)
    }
}

impl Resolve for CheckedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let resolver = *self;
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let allowed: Vec<SocketAddr> = found
                .filter(|address| resolver.allows(address.ip()))
                .collect();
            if allowed.is_empty() {
                return Err(format!(
                    "{} leads to an address that Runtime may not use. A public one needs https://, \
                     and a private one has to be confirmed",
                    name.as_str()
                )
                .into());
            }

            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(address: &str, allow_private: bool) -> &'static str {
        match check_as_written(address, allow_private) {
            Ok(_) => "allowed",
            Err(AddressError::Invalid) => "invalid",
            Err(AddressError::NotEncrypted) => "not encrypted",
            Err(AddressError::Private(_)) => "private",
            Err(AddressError::Reserved) => "reserved",
        }
    }

    #[test]
    fn private_addresses_need_confirming_and_reserved_ones_are_always_refused() {
        for (address, unconfirmed, confirmed) in [
            ("https://mcp.example.com/mcp", "allowed", "allowed"),
            ("http://mcp.example.com/mcp", "not encrypted", "allowed"),
            ("https://1.1.1.1/mcp", "allowed", "allowed"),
            ("http://1.1.1.1/mcp", "not encrypted", "not encrypted"),
            ("http://localhost:3000", "private", "allowed"),
            ("https://127.0.0.1", "private", "allowed"),
            ("https://0x7f000001", "private", "allowed"),
            ("https://[::1]", "private", "allowed"),
            ("https://[::ffff:10.0.0.1]", "private", "allowed"),
            ("https://10.1.2.3", "private", "allowed"),
            ("https://192.168.1.4", "private", "allowed"),
            ("https://100.64.0.1", "private", "allowed"),
            ("https://[fd00::1]", "private", "allowed"),
            ("https://169.254.169.254/latest", "reserved", "reserved"),
            ("https://[fe80::1]", "reserved", "reserved"),
            ("https://0.0.0.0", "reserved", "reserved"),
            ("file:///etc/passwd", "invalid", "invalid"),
            ("ftp://example.com", "invalid", "invalid"),
            ("https://sam:secret@example.com", "invalid", "invalid"),
            ("example.com", "invalid", "invalid"),
        ] {
            assert_eq!(outcome(address, false), unconfirmed, "{address}");
            assert_eq!(outcome(address, true), confirmed, "{address} confirmed");
        }
    }

    #[test]
    fn a_name_needs_confirming_when_only_private_addresses_are_left() {
        let public = IpAddr::from([1, 1, 1, 1]);
        let private = IpAddr::from([10, 1, 2, 3]);
        let reserved = IpAddr::from([169, 254, 169, 254]);
        for (found, encrypted, unencrypted) in [
            (vec![private], true, true),
            (vec![private, reserved], true, true),
            (vec![public, private], false, true),
            (vec![public], false, false),
            (vec![reserved], false, false),
            (vec![], false, false),
        ] {
            assert_eq!(is_only_private(true, found.iter().copied()), encrypted);
            assert_eq!(is_only_private(false, found.iter().copied()), unencrypted);
        }
    }

    #[tokio::test]
    async fn a_name_that_leads_to_this_machine_is_refused_when_connecting() {
        let public = Url::parse("https://mcp.example.com").unwrap();
        let resolver = CheckedResolver {
            policy: OAuthAddressPolicy::new(&public),
            is_encrypted: true,
        };

        let result = resolver.resolve("localhost".parse().unwrap()).await;

        assert!(result.is_err());
    }

    #[test]
    fn a_name_without_encryption_may_only_lead_to_a_private_address() {
        let address = Url::parse("http://mcp.example.com").unwrap();
        let resolver = CheckedResolver {
            policy: OAuthAddressPolicy::new(&address).allowing_private_addresses(),
            is_encrypted: false,
        };

        assert!(resolver.allows([10, 1, 2, 3].into()));
        assert!(!resolver.allows([1, 1, 1, 1].into()));
    }
}
