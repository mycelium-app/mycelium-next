//! What is fixed about the providers of models.

use crate::settings::ApiFormat;

/// How a request carries a provider's API key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyForm {
    Bearer,
    ApiKeyHeader,
}

impl KeyForm {
    /// The name of the header.
    pub fn header(self) -> &'static str {
        match self {
            Self::Bearer => "Authorization",
            Self::ApiKeyHeader => "x-api-key",
        }
    }

    /// The value of the header, with `{}` for the key.
    pub fn format(self) -> &'static str {
        match self {
            Self::Bearer => "Bearer {}",
            Self::ApiKeyHeader => "{}",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Provider {
    /// As OpenCode names it.
    pub id: &'static str,
    /// Where its API is.
    pub host: &'static str,
    pub key: KeyForm,
    /// The environment variable that an agent reads its key from.
    pub key_variable: Option<&'static str>,
    /// The hosts that every agent reaches to use it.
    pub sites: &'static [&'static str],
    /// `None` if a person is not offered it as an account with an API key.
    pub offered: Option<Offered>,
}

/// What a person who adds an API key does not have to enter.
#[derive(Debug, PartialEq, Eq)]
pub struct Offered {
    pub name: &'static str,
    pub address: &'static str,
    pub formats: &'static [ApiFormat],
}

pub const OPENAI: Provider = Provider {
    id: "openai",
    host: "api.openai.com",
    key: KeyForm::Bearer,
    key_variable: Some("OPENAI_API_KEY"),
    sites: &["api.openai.com", "auth.openai.com", "chatgpt.com"],
    offered: None,
};

pub const ANTHROPIC: Provider = Provider {
    id: "anthropic",
    host: "api.anthropic.com",
    key: KeyForm::ApiKeyHeader,
    key_variable: Some("ANTHROPIC_API_KEY"),
    sites: &["api.anthropic.com"],
    offered: None,
};

pub const MISTRAL: Provider = Provider {
    id: "mistral",
    host: "api.mistral.ai",
    key: KeyForm::Bearer,
    key_variable: Some("MISTRAL_API_KEY"),
    sites: &["api.mistral.ai"],
    offered: None,
};

pub const OPENCODE: Provider = Provider {
    id: "opencode",
    host: "opencode.ai",
    key: KeyForm::Bearer,
    key_variable: Some("OPENCODE_API_KEY"),
    sites: &["opencode.ai"],
    offered: None,
};

pub const OPENROUTER: Provider = Provider {
    id: "openrouter",
    host: "openrouter.ai",
    key: KeyForm::Bearer,
    key_variable: None,
    sites: &["openrouter.ai"],
    offered: Some(Offered {
        name: "OpenRouter",
        address: "https://openrouter.ai/api/v1",
        formats: &[
            ApiFormat::AnthropicMessages,
            ApiFormat::OpenaiResponses,
            ApiFormat::OpenaiChatCompletions,
        ],
    }),
};

pub const SUBQ: Provider = Provider {
    id: "subq",
    host: "api.subq.ai",
    key: KeyForm::Bearer,
    key_variable: None,
    sites: &["api.subq.ai"],
    offered: Some(Offered {
        name: "SubQ",
        address: "https://api.subq.ai/v1",
        formats: &[ApiFormat::OpenaiChatCompletions],
    }),
};

pub const ALL: [&Provider; 6] = [&OPENAI, &ANTHROPIC, &MISTRAL, &OPENCODE, &OPENROUTER, &SUBQ];

pub fn with_id(id: &str) -> Option<&'static Provider> {
    ALL.into_iter().find(|provider| provider.id == id)
}

/// The provider whose API is at exactly this host.
pub fn with_host(host: &str) -> Option<&'static Provider> {
    ALL.into_iter().find(|provider| provider.host == host)
}

/// The provider whose API is at the host of this `http` or `https` address, with any port
/// and path.
pub fn with_address(address: &str) -> Option<&'static Provider> {
    let after_scheme = address
        .strip_prefix("https://")
        .or_else(|| address.strip_prefix("http://"))?;
    let authority = after_scheme.split(['/', '\\', '?', '#']).next()?;
    let host_and_port = authority.rsplit('@').next()?;
    let host = host_and_port.split(':').next()?;
    with_host(host)
}
