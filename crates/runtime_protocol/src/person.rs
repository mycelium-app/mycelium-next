//! What a window and `runtime_mcp` say on a channel through which a person uses an MCP
//! server's web API as themselves. `docs-agent/mcp-extensions.md` has the rules.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

/// The most bytes in one part of a body.
pub const LONGEST_PART: usize = 128 * 1024;
/// How many parts of one body can be on the way without [`FromWindow::Received`] or
/// [`ToWindow::Received`].
pub const PARTS_AT_ONCE: usize = 2;
/// How many requests can run at once on a channel. Following does not count.
pub const REQUESTS_AT_ONCE: usize = 8;
/// How many bytes of [`ToWindow::Changed`], as sent, can be unconfirmed.
pub const MOST_UNCONFIRMED_CHANGES: usize = 1024 * 1024;
/// The most bytes in [`FromWindow::Request::path`].
pub const LONGEST_PATH: usize = 8 * 1024;

/// Chosen by the window. Each one is higher than all before it on the channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestId(pub u64);

/// Part of a body: base64 on the wire. Printing it for debugging shows only its length.
#[derive(Clone, PartialEq, Eq)]
pub struct Part(pub Vec<u8>);

impl std::fmt::Debug for Part {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "[{} bytes]", self.0.len())
    }
}

impl Serialize for Part {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Part {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD.decode(text).map(Self).map_err(D::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromWindow {
    Request {
        id: RequestId,
        /// `GET`, `POST`, `PUT`, `PATCH` or `DELETE`.
        method: String,
        /// Added to the server's address for requests, encoded as it goes there.
        path: String,
        content_type: Option<String>,
        /// Bytes in the body, 0 without one.
        length: u64,
    },
    Body {
        id: RequestId,
        bytes: Part,
    },
    /// The window has used one part of the answer, or one change.
    Received {
        id: RequestId,
    },
    /// Asks for the server's live changes.
    Follow {
        id: RequestId,
    },
    /// Ends a request, or stops following.
    Cancel {
        id: RequestId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToWindow {
    Answer {
        id: RequestId,
        status: u16,
        content_type: Option<String>,
        /// `None` if the server did not say it.
        length: Option<u64>,
    },
    Body {
        id: RequestId,
        bytes: Part,
    },
    /// One part was taken for sending. Only [`ToWindow::Answer`] says that the server has it.
    Received {
        id: RequestId,
    },
    Following {
        id: RequestId,
    },
    /// One live change, as the server sent it.
    Changed {
        id: RequestId,
        text: String,
    },
    /// The answer is complete. Nothing follows for this ID.
    Finished {
        id: RequestId,
    },
    /// It ended early. Nothing follows for this ID.
    Failed {
        id: RequestId,
        reason: FailedReason,
        /// For a person to read.
        message: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailedReason {
    /// The server may have acted on the request if it was already sent.
    Unreachable,
    TooSlow,
    BadAnswer,
    /// Nothing was sent.
    Refused,
    Cancelled,
    /// From a newer version.
    #[serde(other)]
    Other,
}
