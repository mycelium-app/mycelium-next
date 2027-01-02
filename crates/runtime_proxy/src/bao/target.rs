//! Which requests are passed on to OpenBao, and what each does there.

use hyper::{HeaderMap, Method, Uri};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use reqwest::Url;
use runtime_protocol::bao::Action;
use runtime_proxy::messages::bao::{Operation, Request};

use crate::git::packets::is_hidden;

const VERSION: &str = "/v1/";
const MOUNTS: &str = "sys/internal/ui/mounts/";
const LOOK_UP_TOKEN: &str = "auth/token/lookup-self";

/// What these belong to has its own rules, also inside a namespace.
const OF_THE_SERVER: [&str; 2] = ["auth", "sys"];
const LOGINS: [&str; 2] = ["login", "oidc"];
const DELETIONS: [&str; 2] = ["delete", "destroy"];
const DELETES_SEVERAL: &str = "batch-delete";

/// They change what a request does, or whose it is.
const REFUSED_HEADERS: [&str; 3] = ["namespace", "override", "wrap"];

const ENCODED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

const UNREADABLE: &str = "Runtime does not pass on a path with an encoded slash, a percent sign, an invisible letter, an empty part, or a part that is only dots";
const OF_THE_SYSTEM: &str =
    "Runtime does not pass on requests for the system of OpenBao, which is everything under sys/";
const OF_TOKENS: &str = "Runtime does not pass on requests for tokens of OpenBao. This chat uses a token that it cannot see";
const A_LOGIN: &str = "Runtime does not pass on logins to OpenBao. This chat is already signed in";

#[derive(Debug, PartialEq, Eq)]
pub struct Target {
    pub request: Request,
    /// Without what comes before the path that it is about.
    pub path: String,
    /// The path and the query to send, written anew.
    pub address: String,
}

/// The refusal says why, for the agent.
pub fn target(method: &Method, uri: &Uri, headers: &HeaderMap) -> Result<Target, String> {
    let refused = headers.keys().find(|name| {
        REFUSED_HEADERS
            .iter()
            .any(|refused| name.as_str().contains(refused))
    });
    if let Some(name) = refused {
        return Err(format!(
            "Runtime does not pass on a request to OpenBao with the header {name}"
        ));
    }

    let path = uri
        .path()
        .strip_prefix(VERSION)
        .ok_or("Runtime passes on only requests to OpenBao that start with /v1/")?;
    let path = decoded(path).ok_or(UNREADABLE)?;
    let query = uri.query().map(|query| format!("?{query}"));
    let address = format!(
        "{VERSION}{}{}",
        encoded(&path),
        query.as_deref().unwrap_or_default()
    );
    let operation = operation(method, query.as_deref())?;
    if operation == Operation::Read {
        if path == LOOK_UP_TOKEN {
            return Ok(Target {
                request: Request::LookUpToken,
                path,
                address,
            });
        }

        if let Some(path) = path.strip_prefix(MOUNTS).filter(|path| !path.is_empty()) {
            return Ok(Target {
                request: Request::LookUpMount,
                path: path.to_owned(),
                address,
            });
        }
    }

    let action = action(operation, &path)?;

    Ok(Target {
        request: Request::Use { operation, action },
        path,
        address,
    })
}

/// Read once, so that nothing after this can read it in another way.
fn decoded(path: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in path.split('/') {
        let part = percent_decode_str(part).decode_utf8().ok()?;
        if part.contains('/') {
            return None;
        }

        parts.push(part);
    }

    Some(parts.join("/")).filter(|path| is_plain(path))
}

/// Whether the path means the same to everyone who reads it, a person too.
pub fn is_plain(path: &str) -> bool {
    let path = path
        .strip_suffix('/')
        .filter(|path| !path.is_empty())
        .unwrap_or(path);

    path.split('/').all(|part| {
        !matches!(part, "" | "." | "..") && !part.contains(['\\', '%']) && !part.contains(is_hidden)
    })
}

pub fn encoded(path: &str) -> String {
    let parts = path
        .split('/')
        .map(|part| utf8_percent_encode(part, ENCODED).to_string());

    parts.collect::<Vec<_>>().join("/")
}

/// OpenBao takes the first of two values and could drop what it cannot read, so there has
/// to be one that is clear.
fn operation(method: &Method, query: Option<&str>) -> Result<Operation, String> {
    match method.as_str() {
        "GET" => {}
        "LIST" => return Ok(Operation::List),
        "SCAN" => return Ok(Operation::Scan),
        "POST" | "PUT" => return Ok(Operation::Write),
        "PATCH" => return Ok(Operation::Patch),
        "DELETE" => return Ok(Operation::Delete),
        _ => {
            return Err(format!(
                "Runtime does not pass on the method {method} to OpenBao"
            ));
        }
    }

    let url = format!("https://localhost/{}", query.unwrap_or_default());
    let url = Url::parse(&url).map_err(|_| UNREADABLE)?;
    let mut lists = url
        .query_pairs()
        .filter(|(name, _)| matches!(&**name, "list" | "scan"));
    let Some((name, value)) = lists.next() else {
        return Ok(Operation::Read);
    };
    let is_wanted = match &*value {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    };

    match is_wanted.filter(|_| lists.next().is_none()) {
        Some(true) if name == "list" => Ok(Operation::List),
        Some(true) => Ok(Operation::Scan),
        Some(false) => Ok(Operation::Read),
        None => Err(format!(
            "Runtime cannot tell whether this request to OpenBao is a list. Send {name}=true once"
        )),
    }
}

/// `None` if the path can mean two things, because a mount or a namespace can have several
/// parts.
pub fn action(operation: Operation, path: &str) -> Result<Option<Action>, String> {
    let parts: Vec<_> = path.split('/').map(str::to_ascii_lowercase).collect();
    let has = |words: &[&str], from: usize| {
        let parts = parts.iter().skip(from);

        parts.into_iter().any(|part| words.contains(&part.as_str()))
    };
    match parts[0].as_str() {
        "sys" => return Err(OF_THE_SYSTEM.to_owned()),
        "auth" if parts.get(1).is_some_and(|mount| mount == "token") => {
            return Err(OF_TOKENS.to_owned());
        }
        "auth" if has(&LOGINS, 2) => return Err(A_LOGIN.to_owned()),
        "auth" => return Ok(Some(plain(operation))),
        _ => {}
    }

    let writes = matches!(operation, Operation::Write | Operation::Patch);
    let is_unclear =
        has(&OF_THE_SERVER, 1) || (writes && (has(&DELETIONS, 1) || has(&[DELETES_SEVERAL], 1)));

    Ok((!is_unclear).then(|| plain(operation)))
}

fn plain(operation: Operation) -> Action {
    match operation {
        Operation::Read => Action::Read,
        Operation::List | Operation::Scan => Action::List,
        Operation::Write | Operation::Patch => Action::Write,
        Operation::Delete => Action::Delete,
    }
}

/// A mount as OpenBao lists it.
pub struct Mount {
    /// From the start of the path, with its namespace and a slash at the end.
    pub path: String,
    pub kind: String,
    /// Keeps earlier versions of its secrets, as kv v2 does.
    pub has_versions: bool,
}

impl Mount {
    /// `None` if the path is one of the server's own.
    pub fn action(&self, operation: Operation, path: &str) -> Option<Action> {
        let is_of_the_server = self.path.split('/').any(|part| {
            OF_THE_SERVER
                .iter()
                .any(|refused| part.eq_ignore_ascii_case(refused))
        });
        let inside = path
            .strip_prefix(&self.path)
            .filter(|_| !is_of_the_server)?;
        let first = inside.split('/').next();
        let deletes = match self.kind.as_str() {
            "kv" => self.has_versions && first.is_some_and(|first| DELETIONS.contains(&first)),
            "identity" | "ns_identity" => inside.ends_with(DELETES_SEVERAL),
            _ => false,
        };

        Some(match plain(operation) {
            Action::Write if deletes => Action::Delete,
            action => action,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use hyper::header::HeaderValue;

    use super::*;

    fn asked(method: &str, address: &str) -> Result<Target, String> {
        let method = Method::from_bytes(method.as_bytes()).unwrap();

        target(&method, &address.parse().unwrap(), &HeaderMap::new())
    }

    fn action_of(method: &str, address: &str) -> Option<Action> {
        match asked(method, address).unwrap().request {
            Request::Use { action, .. } => action,
            request => panic!("{request:?}"),
        }
    }

    #[test]
    fn each_method_is_one_kind_of_action() {
        for (method, address, action) in [
            ("GET", "/v1/secret/data/harvest", Action::Read),
            ("GET", "/v1/secret/data/harvest?version=2", Action::Read),
            ("GET", "/v1/secret/metadata/?list=false", Action::Read),
            ("GET", "/v1/secret/metadata/?list=true", Action::List),
            ("GET", "/v1/secret/metadata?a=b&list=T", Action::List),
            ("GET", "/v1/secret/metadata?%6Cist=1", Action::List),
            ("GET", "/v1/secret/metadata?scan=true", Action::List),
            ("LIST", "/v1/secret/metadata", Action::List),
            ("SCAN", "/v1/secret/metadata", Action::List),
            ("POST", "/v1/secret/data/harvest", Action::Write),
            ("PUT", "/v1/transit/sign/harbour", Action::Write),
            ("PUT", "/v1/secret/metadata?list=true", Action::Write),
            ("PATCH", "/v1/secret/data/harvest", Action::Write),
            ("PUT", "/v1/secret/undelete/harvest", Action::Write),
            ("DELETE", "/v1/secret/metadata/harvest", Action::Delete),
            ("GET", "/v1/auth/approle/role/harbour", Action::Read),
            ("POST", "/v1/auth/approle/role/harbour", Action::Write),
        ] {
            assert_eq!(
                action_of(method, address),
                Some(action),
                "{method} {address}"
            );
        }
    }

    #[test]
    fn what_only_the_mounts_tell_is_left_open() {
        for (method, address) in [
            ("POST", "/v1/secret/delete/harvest"),
            ("PUT", "/v1/secret/destroy/harvest"),
            ("PUT", "/v1/team/secret/%64elete/harvest"),
            ("POST", "/v1/identity/entity/batch-delete"),
            ("GET", "/v1/team/sys/policies/acl/root"),
            ("GET", "/v1/team/auth/token/lookup-self"),
            ("GET", "/v1/secret/data/AUTH/harvest"),
        ] {
            assert_eq!(action_of(method, address), None, "{method} {address}");
        }
    }

    #[test]
    fn a_mount_tells_what_a_path_means() {
        let mount = |path: &str, kind: &str, has_versions| Mount {
            path: path.to_owned(),
            kind: kind.to_owned(),
            has_versions,
        };
        let secret = mount("secret/", "kv", true);
        let action = |mount: &Mount, path| mount.action(Operation::Write, path);

        assert_eq!(action(&secret, "secret/delete/a"), Some(Action::Delete));
        assert_eq!(action(&secret, "secret/destroy/a"), Some(Action::Delete));
        assert_eq!(action(&secret, "secret/data/delete/a"), Some(Action::Write));
        assert_eq!(action(&secret, "secret/data/auth/a"), Some(Action::Write));
        assert_eq!(
            secret.action(Operation::Read, "secret/data/sys"),
            Some(Action::Read)
        );
        let first = mount("first/", "kv", false);
        assert_eq!(action(&first, "first/delete/a"), Some(Action::Write));
        let inner = mount("team/kv/", "kv", true);
        assert_eq!(action(&inner, "team/kv/delete/a"), Some(Action::Delete));
        let people = mount("identity/", "identity", false);
        assert_eq!(
            action(&people, "identity/entity/batch-delete"),
            Some(Action::Delete)
        );
        for (own, path) in [
            ("team/sys/", "team/sys/policies"),
            ("team/auth/token/", "team/auth/token/create"),
            ("other/", "secret/data/auth"),
        ] {
            assert_eq!(action(&mount(own, "kv", true), path), None, "{path}");
        }
    }

    #[test]
    fn requests_for_tokens_logins_and_the_system_are_refused() {
        for (method, address) in [
            ("POST", "/v1/auth/token/create"),
            ("POST", "/v1/auth/token/lookup-self"),
            ("GET", "/v1/auth/token/lookup-self?list=true"),
            ("GET", "/v1/auth/token/lookup-self/"),
            ("POST", "/v1/auth/token/renew-self"),
            ("POST", "/v1/auth/%74oken/create"),
            ("LIST", "/v1/auth/token/accessors"),
            ("POST", "/v1/auth/approle/login"),
            ("PUT", "/v1/auth/userpass/login/sam"),
            ("POST", "/v1/auth/jwt/oidc/auth_url"),
            ("GET", "/v1/sys/policies/acl/root"),
            ("PUT", "/v1/sys/wrapping/unwrap"),
            ("PUT", "/v1/sys/internal/ui/mounts/secret"),
            ("GET", "/v1/sys/internal/ui/mounts"),
            ("GET", "/v1/sys/internal/ui/mounts/"),
            ("GET", "/v1/sys"),
            ("GET", "/v1/SYS/health"),
        ] {
            assert!(asked(method, address).is_err(), "{method} {address}");
        }
    }

    #[test]
    fn a_path_that_could_be_read_in_two_ways_is_refused() {
        for address in [
            "/v1/secret%2Fdata/harvest",
            "/v1/secret%2fdata/harvest",
            "/v1/secret%252Fdata/harvest",
            "/v1/secret%5Cdata",
            "/v1/secret/../sys/policies",
            "/v1/secret/%2E%2e/sys/policies",
            "/v1/secret/./harvest",
            "/v1/secret//harvest",
            "/v1//sys/policies",
            "/v1/secret/%00",
            "/v1/secret/%ff",
            "/v1/secret/har%E2%80%8Bvest",
            "/v1/secret/%E2%80%AEtsevrah",
            "/v1/secret/harvest//",
            "/v1/",
            "/v1",
            "/v2/secret",
            "/ui/",
            "/v1/secret?list=yes",
            "/v1/secret?list=false&list=true",
            "/v1/secret?list=true&scan=true",
        ] {
            assert!(asked("GET", address).is_err(), "{address}");
        }

        for method in ["HEAD", "OPTIONS", "TRACE", "get", "MOVE"] {
            assert!(
                asked(method, "/v1/secret/data/harvest").is_err(),
                "{method}"
            );
        }
    }

    #[test]
    fn a_header_that_changes_the_request_is_refused() {
        for name in [
            "X-Vault-Wrap-TTL",
            "X-Vault-Wrap-Format",
            "X-Vault-Namespace",
            "X-HTTP-Method-Override",
            "X-Method-Override",
        ] {
            let mut headers = HeaderMap::new();
            let name = hyper::header::HeaderName::from_bytes(name.as_bytes()).unwrap();
            headers.insert(name.clone(), HeaderValue::from_static("DELETE"));
            let address = "/v1/secret/data/harvest".parse().unwrap();

            assert!(target(&Method::GET, &address, &headers).is_err(), "{name}");
        }
    }

    #[test]
    fn what_bao_needs_to_start_is_known() {
        let mount = asked("GET", "/v1/sys/internal/ui/mounts/secret/harvest").unwrap();
        assert_eq!(mount.request, Request::LookUpMount);
        assert_eq!(mount.path, "secret/harvest");
        let token = asked("GET", "/v1/auth/token/lookup-self").unwrap();
        assert_eq!(token.request, Request::LookUpToken);
    }

    #[test]
    fn an_address_is_written_anew() {
        let target = asked("GET", "/v1/secret/%64ata/a%20b?version=2").unwrap();

        assert_eq!(target.path, "secret/data/a b");
        assert_eq!(target.address, "/v1/secret/data/a%20b?version=2");
    }
}
