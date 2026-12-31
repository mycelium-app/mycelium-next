//! Runtime's own MCP server. It is reached and signed for like the server of an app, and
//! runs inside this program.

use runtime_index::Among;
use runtime_log::ChatState;
use runtime_protocol::{
    app::{Kind, OpenedBy},
    id::{AppId, ChatId},
    raw::RawJson,
    search::Source,
    signed_call::{self, audience_of},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::{
    chats::Chats,
    clock::now,
    network::{ChannelArriving, ChannelEnd},
};

pub const NAME: &str = "Mycelium Runtime";
/// No installed app can have it.
pub const ID: &str = "runtime";
/// Of those that begin with `initialize`, the newest.
const MCP_VERSION: &str = "2025-11-25";
const SEARCH_CHATS: &str = "search_chats";
const MOST_FOUND: usize = 20;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const REFUSED: i32 = -32000;

pub fn id() -> AppId {
    AppId::new(ID)
}

#[derive(Deserialize)]
struct Message {
    /// A message without one wants no answer.
    id: Option<Value>,
    method: Option<String>,
    params: Option<RawJson>,
}

#[derive(Deserialize)]
struct Call {
    name: String,
    arguments: Option<RawJson>,
    #[serde(rename = "_meta", default)]
    meta: Meta,
}

#[derive(Default, Deserialize)]
struct Meta {
    #[serde(rename = "mycelium/call")]
    signature: Option<String>,
}

#[derive(Deserialize)]
struct SearchChats {
    text: String,
}

struct Failure {
    code: i32,
    message: String,
}

/// Answers only `runtime_mcp`, never a window.
pub async fn serve(chats: Chats, mut arriving: mpsc::Receiver<ChannelArriving>) {
    while let Some(ChannelArriving { by, end }) = arriving.recv().await {
        if by == OpenedBy::Mcp {
            tokio::spawn(answer_all(chats.clone(), end));
        }
    }
}

async fn answer_all(chats: Chats, mut end: ChannelEnd) {
    while let Ok((message, _room)) = end.from_other.next().await {
        let Ok(message) = message.read::<Message>() else {
            continue;
        };
        let (Some(id), Some(method)) = (message.id, message.method) else {
            continue;
        };
        let mut answer = json!({ "jsonrpc": "2.0", "id": id });
        match answer_one(&chats, &method, message.params).await {
            Ok(result) => answer["result"] = result,
            Err(Failure { code, message }) => {
                answer["error"] = json!({ "code": code, "message": message });
            }
        }

        let answer = RawJson::of(&answer).expect("a JSON value is always valid JSON");
        if !end.to_other.send(answer) {
            return;
        }
    }
}

async fn answer_one(
    chats: &Chats,
    method: &str,
    params: Option<RawJson>,
) -> Result<Value, Failure> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": MCP_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": ID, "version": chats.network().routing().version() },
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": [{
            "name": SEARCH_CHATS,
            "title": "Search chats",
            "description": format!(
                "Finds titles and messages in the chats of the groups that let you read them. Each one has every word of the text, or a word that begins with it. Answers the newest {MOST_FOUND}. It covers the chats that the control plane node answering you holds."
            ),
            "inputSchema": {
                "type": "object",
                "properties": { "text": { "type": "string", "description": "The words to look for" } },
                "required": ["text"],
            },
            "_meta": { (Kind::KEY): Kind::Read },
        }] })),
        "tools/call" => call(chats, params).await,
        _ => Err(Failure {
            code: METHOD_NOT_FOUND,
            message: format!("There is no method {method} here"),
        }),
    }
}

async fn call(chats: &Chats, params: Option<RawJson>) -> Result<Value, Failure> {
    let call = params.and_then(|params| params.read::<Call>().ok());
    let call = call.ok_or_else(|| Failure {
        code: INVALID_PARAMS,
        message: "A call needs the name of a tool".to_owned(),
    })?;
    let caller = calling_chat(chats, &call).await.ok_or_else(|| Failure {
        code: REFUSED,
        message: "Runtime did not sign this call for this tool and these arguments.".to_owned(),
    })?;
    if call.name != SEARCH_CHATS {
        return Err(Failure {
            code: INVALID_PARAMS,
            message: format!("There is no tool {} here", call.name),
        });
    }

    let arguments = call.arguments.map(|arguments| arguments.read());
    let Some(Ok(SearchChats { text })) = arguments else {
        return Ok(described("Give the words to look for as text", true));
    };
    Ok(match search(chats, caller, text).await {
        Ok(found) => described(&found, false),
        Err(reason) => described(&reason, true),
    })
}

/// `None` if Runtime did not sign exactly this call just now.
async fn calling_chat(chats: &Chats, call: &Call) -> Option<ChatId> {
    let signature = call.meta.signature.as_deref()?;
    let network = chats.network().identity_for_apps().await?;
    let received = signed_call::Call {
        network: &network.id,
        audience: &audience_of(&id()),
        tool: &call.name,
        arguments: call.arguments.as_ref(),
    };
    let checked = signed_call::check(&received, &network.key, signature, now().0 / 1000)?;
    checked.origin.chat.parse().ok()
}

async fn search(chats: &Chats, caller: ChatId, text: String) -> Result<String, String> {
    let groups = chats.network().groups_open_to(caller);
    let groups = groups.map_err(|error| error.message)?;
    if groups.is_empty() {
        return Ok("No group lets this chat read its chats, so there is nothing to search. A person can allow it in the settings of a group.".to_owned());
    }

    let among = Among::Groups(groups.clone());
    let network = chats.network().clone();
    let is_open = move |chat, _: &ChatState| {
        let group = network.recorded_group(chat);
        group.is_some_and(|group| groups.contains(&group))
    };
    let found = chats.search().find(text, among, MOST_FOUND, is_open).await;
    let found = found.map_err(|error| error.message)?;
    let found = found.into_iter().map(|it| {
        json!({
            "chat": it.found.chat,
            "title": it.title,
            "found_in": match it.found.source {
                Source::Title => "the title",
                Source::Person => "a message of a person",
                Source::Agent => "a message of the agent",
            },
            "unix_milliseconds": it.found.at,
            "extract": it.found.extract.text,
        })
    });
    Ok(Value::from_iter(found).to_string())
}

fn described(text: &str, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}
