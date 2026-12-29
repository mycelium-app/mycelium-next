use agent_client_protocol::v2::schema;
use runtime_protocol::raw::RawJson;
use serde::{Deserialize, Serialize};

/// A JSON-RPC message, read far enough to know what it is.
#[derive(Deserialize)]
pub(crate) struct Envelope {
    pub id: Option<RawJson>,
    pub method: Option<String>,
    pub params: Option<RawJson>,
    pub result: Option<RawJson>,
    pub error: Option<schema::Error>,
}

impl Envelope {
    pub fn params<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        self.params.as_ref()?.read().ok()
    }

    pub fn result<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        self.result.as_ref()?.read().ok()
    }
}

#[derive(Serialize)]
struct Outgoing<'a, P: Serialize> {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a RawJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<&'a P>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<&'a P>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a schema::Error>,
}

impl<P: Serialize> Outgoing<'_, P> {
    const EMPTY: Self = Self {
        jsonrpc: "2.0",
        id: None,
        method: None,
        params: None,
        result: None,
        error: None,
    };
}

pub(crate) fn request<P: Serialize>(
    id: &str,
    method: &str,
    params: &P,
) -> serde_json::Result<RawJson> {
    let id = RawJson::of(&id)?;
    RawJson::of(&Outgoing {
        id: Some(&id),
        method: Some(method),
        params: Some(params),
        ..Outgoing::EMPTY
    })
}

pub(crate) fn request_without_params(id: &RawJson, method: &str) -> serde_json::Result<RawJson> {
    RawJson::of(&Outgoing::<()> {
        id: Some(id),
        method: Some(method),
        ..Outgoing::EMPTY
    })
}

pub(crate) fn notification<P: Serialize>(method: &str, params: &P) -> serde_json::Result<RawJson> {
    RawJson::of(&Outgoing {
        method: Some(method),
        params: Some(params),
        ..Outgoing::EMPTY
    })
}

pub(crate) fn answer<P: Serialize>(id: &RawJson, result: &P) -> serde_json::Result<RawJson> {
    RawJson::of(&Outgoing {
        id: Some(id),
        result: Some(result),
        ..Outgoing::EMPTY
    })
}

pub(crate) fn refusal(id: &RawJson, error: &schema::Error) -> serde_json::Result<RawJson> {
    RawJson::of(&Outgoing::<()> {
        id: Some(id),
        error: Some(error),
        ..Outgoing::EMPTY
    })
}
