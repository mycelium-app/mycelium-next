//! Secret variables for the agent that Runtime hands over under other names, because
//! `LD_PRELOAD` or `PATH` would otherwise count outside the sandbox too. They stay in the
//! environment of each process on the way to the guard, which gives them their names. No
//! other program outside the sandbox gets them.

use std::{collections::BTreeMap, env, ffi::OsString, process::Command};

use crate::settings::Settings;

pub const PREFIX: &str = "MYCELIUM_RUNTIME_GIVEN_";

/// What the sandbox sets itself, whatever the case of the name.
const OWN: [&str; 19] = [
    "ALL_PROXY",
    "AWS_CA_BUNDLE",
    "BROWSER",
    "CODEX_CA_CERTIFICATE",
    "CURL_CA_BUNDLE",
    "GIT_ATTR_NOSYSTEM",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_SSL_CAINFO",
    "HOME",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NODE_EXTRA_CA_CERTS",
    "NODE_USE_ENV_PROXY",
    "NO_PROXY",
    "REQUESTS_CA_BUNDLE",
    "SSL_CERT_FILE",
    "TMPDIR",
    "TMPPREFIX",
];

/// By the names that the agent sees.
pub fn variables() -> BTreeMap<String, OsString> {
    let given = env::vars_os().filter_map(|(name, value)| {
        let name = name.to_str()?.strip_prefix(PREFIX)?;

        Some((name.to_owned(), value))
    });

    given.collect()
}

/// The name of one that would replace what the sandbox sets.
pub fn replaces_own(settings: &Settings) -> Option<String> {
    let logins = &settings.harness.logins;
    let is_own = |name: &String| {
        let name = name.to_ascii_uppercase();
        let is_of_a_login = logins.iter().enumerate().any(|(number, login)| {
            name == login.variable.to_ascii_uppercase()
                || name == format!("LOGIN_{number}_BASE_URL")
        });

        is_of_a_login || name.starts_with("NONO_") || OWN.contains(&name.as_str())
    };

    variables().into_keys().find(is_own)
}

pub fn keep_from(command: &mut Command) {
    for name in variables().keys() {
        command.env_remove(format!("{PREFIX}{name}"));
    }
}
