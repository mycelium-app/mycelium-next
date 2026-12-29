//! The app's side of the connection: JSON-RPC, one message on each line.

use runtime_protocol::raw::RawJson;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::AsyncWriteExt,
    sync::mpsc::{self, UnboundedSender},
    task::JoinHandle,
};

pub const INVALID_REQUEST: i32 = -32600;
pub const METHOD_NOT_FOUND: i32 = -32601;
pub const INVALID_PARAMS: i32 = -32602;
pub const INTERNAL_ERROR: i32 = -32603;
pub const PARSE_ERROR: i32 = -32700;
pub const SESSION_NOT_FOUND: i32 = -32002;
pub const QUOTA_EXCEEDED: i32 = -32003;
pub const UNSUPPORTED_VERSION: i32 = -32022;
pub const CANCELLED: i32 = -32800;

/// Any JSON-RPC message, with its parts as they arrived.
#[derive(Deserialize)]
pub struct Message {
    pub id: Option<RawJson>,
    pub method: Option<String>,
    pub params: Option<RawJson>,
    pub result: Option<RawJson>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Failure {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl Failure {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// Where messages to the app go. They are written in order, and sending never waits.
#[derive(Clone)]
pub struct App(UnboundedSender<String>);

impl App {
    /// The task ends once every clone is dropped and everything is written.
    pub fn start() -> (Self, JoinHandle<()>) {
        let (lines, mut to_write) = mpsc::unbounded_channel::<String>();
        let writer = tokio::spawn(async move {
            let mut stdout = tokio::io::stdout();
            while let Some(line) = to_write.recv().await {
                let written = stdout.write_all(line.as_bytes()).await;
                if written.is_err() || stdout.flush().await.is_err() {
                    return;
                }
            }
        });
        (Self(lines), writer)
    }

    #[cfg(test)]
    pub fn to_channel() -> (Self, mpsc::UnboundedReceiver<String>) {
        let (lines, received) = mpsc::unbounded_channel();
        (Self(lines), received)
    }

    pub fn answer(&self, id: &RawJson, result: impl Serialize) {
        #[derive(Serialize)]
        struct Answer<'a, T> {
            jsonrpc: &'static str,
            id: &'a RawJson,
            result: T,
        }

        self.send(&Answer {
            jsonrpc: "2.0",
            id,
            result,
        });
    }

    pub fn refuse(&self, id: &RawJson, error: &Failure) {
        #[derive(Serialize)]
        struct Refusal<'a> {
            jsonrpc: &'static str,
            id: &'a RawJson,
            error: &'a Failure,
        }

        self.send(&Refusal {
            jsonrpc: "2.0",
            id,
            error,
        });
    }

    pub fn notify(&self, method: &str, params: impl Serialize) {
        self.call(None, method, params);
    }

    pub fn request(&self, id: u64, method: &str, params: impl Serialize) {
        self.call(Some(id), method, params);
    }

    fn call(&self, id: Option<u64>, method: &str, params: impl Serialize) {
        #[derive(Serialize)]
        struct Call<'a, T> {
            jsonrpc: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            id: Option<u64>,
            method: &'a str,
            params: T,
        }

        self.send(&Call {
            jsonrpc: "2.0",
            id,
            method,
            params,
        });
    }

    fn send(&self, message: &impl Serialize) {
        let line = serde_json::to_string(message).expect("messages are always valid JSON");
        let _ = self.0.send(line + "\n");
    }
}
