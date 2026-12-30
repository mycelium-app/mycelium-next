//! The names of environment variables that an app may not give to an agent.

use crate::{agents, id::HarnessId};

struct Refused {
    names: &'static [&'static str],
    starts: &'static [&'static str],
    ends: &'static [&'static str],
}

impl Refused {
    fn refuses(&self, name: &str) -> bool {
        self.names.contains(&name)
            || self.starts.iter().any(|start| name.starts_with(start))
            || self.ends.iter().any(|end| name.ends_with(end))
    }
}

const FOR_ALL: Refused = Refused {
    names: &[
        "HOME",
        "PATH",
        "SHELL",
        "USER",
        "TMPDIR",
        "ENV",
        "BASH_ENV",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "CURL_CA_BUNDLE",
        "REQUESTS_CA_BUNDLE",
        "NODE_EXTRA_CA_CERTS",
        "NODE_TLS_REJECT_UNAUTHORIZED",
        "NODE_USE_ENV_PROXY",
        "NODE_OPTIONS",
        "NODE_PATH",
        "PYTHONPATH",
        "PYTHONHOME",
        "PYTHONSTARTUP",
    ],
    starts: &[
        "LD_",
        "DYLD_",
        "BUN_",
        "XDG_",
        "GIT_",
        "MYCELIUM_",
        "RUNTIME_KEEPER_",
    ],
    ends: &[],
};

const OF_HARNESS: [(&str, Refused); 4] = [
    (
        agents::CLAUDE_CODE.id,
        Refused {
            names: &[],
            starts: &[
                "ANTHROPIC_",
                "CLAUDE_",
                "DISABLE_",
                "BASH_",
                "MAX_THINKING_TOKENS",
                "IS_SANDBOX",
            ],
            ends: &[],
        },
    ),
    (
        agents::CODEX.id,
        Refused {
            names: &[],
            starts: &[
                "CODEX_",
                "OPENAI_",
                "MODEL_PROVIDER",
                "DEFAULT_AUTH_REQUEST",
                "INITIAL_AGENT_MODE",
                "APP_SERVER_LOGS",
                "DISABLE_MCP_CONFIG_FILTERING",
            ],
            ends: &[],
        },
    ),
    (
        agents::OPENCODE.id,
        Refused {
            names: &[],
            starts: &["OPENCODE_", "ANTHROPIC_", "OPENAI_", "MISTRAL_"],
            ends: &["_BASE_URL"],
        },
    ),
    (
        agents::VIBE.id,
        Refused {
            names: &["PYTHON_KEYRING_BACKEND"],
            starts: &["VIBE_", "MISTRAL_"],
            ends: &[],
        },
    ),
];

/// Whether an app may not give an agent of this harness a variable of this name, because it
/// could move the login, send it elsewhere, run a program beside the agent or change what
/// Runtime decides. Case does not count, because it does not for Vibe and for proxies. An
/// unknown harness has only the names that count for all.
pub fn is_refused_for(harness: &HarnessId, name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    let mut of_harness = OF_HARNESS.iter().filter(|(id, _)| *id == harness.as_str());
    FOR_ALL.refuses(&name) || of_harness.any(|(_, refused)| refused.refuses(&name))
}

/// Whether that holds for any harness. For a chat that can move between agents.
pub fn is_refused_for_any(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    let mut of_harness = OF_HARNESS.iter();
    FOR_ALL.refuses(&name) || of_harness.any(|(_, refused)| refused.refuses(&name))
}
