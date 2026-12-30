use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use runtime_protocol::{
    app::{self, ChannelId, Kind, ONLY_FOR_KEY},
    client::RequestError,
    command::Command,
    id::{ChatId, GroupId, Tag},
    raw::RawJson,
    signed_call::{self, Checked, audience_of},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{BoxFuture, Runtime, lock};

/// The only version of MCP that is spoken here, newest of those that begin with
/// `initialize`.
pub(super) const MCP_VERSION: &str = "2025-11-25";
/// In the `_meta` of a result, for a call that a person has to allow first.
pub(super) const ASK_FIRST_KEY: &str = "mycelium/ask_first";
/// In the `_meta` of a result, one line for the person.
pub(super) const NOTE_KEY: &str = "mycelium/note";

const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const REFUSED: i32 = -32000;
/// A signature is usable for 65 seconds, and may come from a clock 5 seconds ahead.
const EARLIER_CALLS_USABLE_FOR: Duration = Duration::from_secs(70);

/// The tools an app offers to agents.
pub trait Tools: Send + Sync {
    fn list(&self) -> Vec<Tool>;

    /// Only [`Caller`] says who calls. Never take a chat or a group from
    /// `arguments` as the caller's.
    fn call(
        &self,
        caller: Caller,
        tool: String,
        arguments: RawJson,
    ) -> BoxFuture<'_, Result<ToolOutput, ToolError>>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    /// At most 40 lower-case letters, digits and `_`, without the app's name.
    pub name: String,
    /// What the person sees on the approval card and in the settings.
    pub title: String,
    pub description: String,
    pub kind: Kind,
    /// JSON Schema of the arguments.
    pub arguments: RawJson,
    /// Only chats with all of these tags are offered it. Empty is every chat. An
    /// older Runtime offers it to all, so refuse the call as well.
    pub only_for: BTreeSet<Tag>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub chat: ChatId,
    /// `None` is No Group.
    pub group: Option<GroupId>,
    /// For showing to a person. Never decide by it.
    pub agent: String,
    /// A person allowed this one call after the app answered `AskFirst`.
    pub approved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOutput {
    /// For the agent.
    pub text: String,
    /// A PNG for the agent. The whole answer has to stay under 1 MiB, with this as base64.
    pub image: Option<Vec<u8>>,
    /// One line for the person, shown in the chat.
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolError {
    /// Repeats the call once a person has allowed it.
    AskFirst,
    /// For the agent to read.
    Failed(String),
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
    meta: CallMeta,
}

#[derive(Default, Deserialize)]
struct CallMeta {
    #[serde(rename = "mycelium/call")]
    signature: Option<String>,
}

#[derive(Clone, Copy, Debug)]
enum Refusal {
    NotSigned,
    Repeated,
}

/// Knows which calls were already made, so that none runs twice.
pub(super) struct AcceptedCalls {
    /// An earlier run of this server could have accepted a call signed before.
    since: u64,
    started: Instant,
    /// The time until which each could be repeated, by its key and ID.
    usable_until: Mutex<HashMap<(String, String), u64>>,
}

impl Default for AcceptedCalls {
    fn default() -> Self {
        Self {
            since: now(),
            started: Instant::now(),
            usable_until: Mutex::default(),
        }
    }
}

impl AcceptedCalls {
    fn add(&self, call: &Checked, now: u64) -> Result<(), Refusal> {
        let earlier_calls_usable = self.started.elapsed() < EARLIER_CALLS_USABLE_FOR;
        if earlier_calls_usable && call.signed_at < self.since {
            return Err(Refusal::Repeated);
        }

        let mut accepted = lock(&self.usable_until);
        accepted.retain(|_, usable_until| *usable_until >= now);
        let id = (call.key_id.clone(), call.id.clone());
        if accepted.contains_key(&id) {
            return Err(Refusal::Repeated);
        }

        accepted.insert(id, call.usable_until);
        Ok(())
    }
}

struct Failure {
    code: i32,
    message: String,
    data: Option<Value>,
}

pub(super) async fn serve(
    runtime: &Runtime,
    channel: ChannelId,
    mut received: mpsc::UnboundedReceiver<RawJson>,
    tools: &Arc<dyn Tools>,
) {
    while let Some(message) = received.recv().await {
        let Ok(message) = message.read::<Message>() else {
            continue;
        };
        let (Some(id), Some(method)) = (message.id, message.method) else {
            continue;
        };
        let result = match method.as_str() {
            "initialize" => Ok(introduce(runtime)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({
                "tools": tools.list().iter().map(describe).collect::<Vec<_>>(),
            })),
            "tools/call" => match accept(runtime, tools.as_ref(), message.params) {
                Ok((caller, call)) => {
                    let (runtime, tools) = (runtime.clone(), tools.clone());
                    tokio::spawn(async move {
                        let running = tokio::spawn(async move {
                            let arguments = call.arguments.unwrap_or_else(no_arguments);
                            tools.call(caller, call.name, arguments).await
                        });
                        let output = running.await.unwrap_or_else(|_| {
                            let reason = "This tool stopped because of a mistake in the app";
                            Err(ToolError::Failed(reason.to_owned()))
                        });
                        answer(&runtime, channel, id, Ok(describe_output(output))).await;
                    });
                    continue;
                }
                Err(failure) => Err(failure),
            },
            _ => Err(Failure {
                code: METHOD_NOT_FOUND,
                message: format!("There is no method {method} here"),
                data: None,
            }),
        };
        answer(runtime, channel, id, result).await;
    }
}

fn introduce(runtime: &Runtime) -> Value {
    let started = lock(&runtime.shared.started);
    let name = started.as_ref().map_or("", |started| started.app.as_str());
    json!({
        "protocolVersion": MCP_VERSION,
        "capabilities": { "tools": { "listChanged": true } },
        "serverInfo": { "name": name, "version": env!("CARGO_PKG_VERSION") },
    })
}

fn describe(tool: &Tool) -> Value {
    let mut meta = json!({ (Kind::KEY): tool.kind });
    if !tool.only_for.is_empty() {
        meta[ONLY_FOR_KEY] = json!(tool.only_for);
    }

    json!({
        "name": tool.name,
        "title": tool.title,
        "description": tool.description,
        "inputSchema": tool.arguments,
        "_meta": meta,
    })
}

fn describe_output(output: Result<ToolOutput, ToolError>) -> Value {
    let text = |text: String| json!([{ "type": "text", "text": text }]);
    match output {
        Ok(ToolOutput {
            text: said,
            image,
            note,
        }) => {
            let mut content = vec![json!({ "type": "text", "text": said })];
            content.extend(image.map(|image| {
                json!({ "type": "image", "data": STANDARD.encode(image), "mimeType": "image/png" })
            }));
            let mut result = json!({ "content": content });
            if let Some(note) = note {
                result["_meta"] = json!({ (NOTE_KEY): note });
            }

            result
        }
        Err(ToolError::Failed(reason)) => json!({ "content": text(reason), "isError": true }),
        Err(ToolError::AskFirst) => json!({
            "content": text("A person has to allow this call first.".to_owned()),
            "isError": true,
            "_meta": { (ASK_FIRST_KEY): true },
        }),
    }
}

fn accept(
    runtime: &Runtime,
    tools: &dyn Tools,
    params: Option<RawJson>,
) -> Result<(Caller, Call), Failure> {
    let call = params.and_then(|params| params.read::<Call>().ok());
    let Some(call) = call else {
        return Err(Failure {
            code: INVALID_PARAMS,
            message: "A call needs the name of a tool".to_owned(),
            data: None,
        });
    };
    let caller = check(runtime, &call).map_err(|refusal| {
        let (code, message) = match refusal {
            Refusal::NotSigned => (
                "call_not_signed",
                "Runtime did not sign this call for this tool and these arguments.",
            ),
            Refusal::Repeated => (
                "call_repeated",
                "This call was already made, or signed before the app started. A retry needs a new signature.",
            ),
        };
        Failure {
            code: REFUSED,
            message: message.to_owned(),
            data: Some(json!({ "code": code })),
        }
    })?;
    if !tools.list().iter().any(|tool| tool.name == call.name) {
        return Err(Failure {
            code: INVALID_PARAMS,
            message: format!("There is no tool {} here", call.name),
            data: None,
        });
    }

    Ok((caller, call))
}

fn check(runtime: &Runtime, call: &Call) -> Result<Caller, Refusal> {
    let started = lock(&runtime.shared.started).clone();
    let started = started.ok_or(Refusal::NotSigned)?;
    let network = started.network.ok_or(Refusal::NotSigned)?;
    let signature = call.meta.signature.as_deref().ok_or(Refusal::NotSigned)?;
    let received = signed_call::Call {
        network: &network.id,
        audience: &audience_of(&started.app),
        tool: &call.name,
        arguments: call.arguments.as_ref(),
    };
    let now = now();
    let checked = signed_call::check(&received, &network.key, signature, now);
    let checked = checked.ok_or(Refusal::NotSigned)?;
    let caller = read_caller(&checked).ok_or(Refusal::NotSigned)?;
    runtime.shared.accepted_calls.add(&checked, now)?;
    Ok(caller)
}

fn read_caller(call: &Checked) -> Option<Caller> {
    let origin = &call.origin;
    let group = match &origin.group {
        Some(group) => Some(group.parse().ok()?),
        None => None,
    };
    Some(Caller {
        chat: origin.chat.parse().ok()?,
        group,
        agent: origin.agent.clone(),
        approved: origin.approved,
    })
}

async fn answer(runtime: &Runtime, channel: ChannelId, id: Value, answer: Result<Value, Failure>) {
    let mut message = match answer {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(failure) => describe_failure(&id, failure),
    };
    loop {
        let sent = runtime.request(Command::App(app::Command::Send {
            channel,
            message: RawJson::of(&message).expect("a JSON value is always valid JSON"),
        }));
        let Err(RequestError::Refused(error)) = sent.await else {
            return;
        };
        if message.get("error").is_some() {
            return;
        }

        let failure = Failure {
            code: REFUSED,
            message: format!("The answer could not be sent: {}", error.message),
            data: None,
        };
        message = describe_failure(&id, failure);
    }
}

fn describe_failure(id: &Value, failure: Failure) -> Value {
    let mut error = json!({ "code": failure.code, "message": failure.message });
    if let Some(data) = failure.data {
        error["data"] = data;
    }

    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

fn no_arguments() -> RawJson {
    RawJson::parse("{}".to_owned()).expect("this is JSON")
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[cfg(all(test, feature = "testing"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::{
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Instant,
    };

    use runtime_protocol::{
        app::{self, ChannelId, Event, Kind},
        command::{Command, FromServer},
        id::{AppId, ChatId, MachineId, Tag},
        raw::RawJson,
        settings::Role,
        signed_call::{Checked, Origin},
    };
    use serde_json::{Value, json};

    use super::{
        AcceptedCalls, Caller, EARLIER_CALLS_USABLE_FOR, Tool, ToolError, ToolOutput, Tools,
    };
    use crate::app::{
        BoxFuture,
        testing::{PretendRuntime, pretend, sign_call},
    };

    /// Counts its calls, and does what the argument `do` says.
    #[derive(Default)]
    struct Counting(AtomicUsize);

    impl Tools for Counting {
        fn list(&self) -> Vec<Tool> {
            let tool = |name: &str, tags: &[&str]| Tool {
                name: name.to_owned(),
                title: name.to_owned(),
                description: name.to_owned(),
                kind: Kind::Read,
                arguments: RawJson::of(&json!({ "type": "object" })).unwrap(),
                only_for: tags.iter().map(|tag| Tag::new(*tag)).collect(),
            };
            vec![tool("read_duty", &[]), tool("list_duties", &["duties"])]
        }

        fn call(
            &self,
            caller: Caller,
            _: String,
            arguments: RawJson,
        ) -> BoxFuture<'_, Result<ToolOutput, ToolError>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                let arguments: Value = arguments.read().unwrap();
                match arguments["do"].as_str() {
                    Some("ask") if !caller.approved => return Err(ToolError::AskFirst),
                    Some("never end") => std::future::pending::<()>().await,
                    Some("panic") => panic!("the test asked for this"),
                    _ => {}
                }

                Ok(ToolOutput {
                    text: "done".to_owned(),
                    image: None,
                    note: Some("Read 1 duty".to_owned()),
                })
            })
        }
    }

    fn start(tools: Arc<Counting>) -> (PretendRuntime, AppId, MachineId) {
        let runtime = pretend();
        let atlas = runtime.add_machine("atlas", Role::ControlPlane);
        let app = AppId::new("swarm");
        let (server, mut messages) = runtime.start_server(&app, &atlas);
        tokio::spawn(async move {
            while let Some(message) = messages.recv().await {
                if let FromServer::App(Event::ChannelOpened { channel, .. }) = message {
                    let (server, tools) = (server.clone(), tools.clone());
                    tokio::spawn(async move { server.serve_tools(channel, tools).await });
                }
            }
        });
        (runtime, app, atlas)
    }

    fn caller() -> Caller {
        Caller {
            chat: ChatId::generate(),
            group: None,
            agent: "Release captain".to_owned(),
            approved: false,
        }
    }

    fn signed(app: &AppId, caller: &Caller, arguments: Value) -> Value {
        let signature = sign_call(app, caller, "read_duty", &arguments);
        call("read_duty", arguments, Some(&signature))
    }

    #[test]
    fn a_call_is_remembered_for_as_long_as_it_could_be_repeated() {
        let accepted = AcceptedCalls {
            since: 0,
            started: Instant::now(),
            usable_until: Mutex::default(),
        };
        let call = signed_at(0);

        accepted.add(&call, 0).unwrap();

        assert!(accepted.add(&call, 65).is_err());
        assert!(accepted.add(&call, 66).is_ok());
    }

    #[test]
    fn a_call_signed_before_the_server_started_is_refused() {
        let accepted = AcceptedCalls {
            since: 100,
            started: Instant::now(),
            usable_until: Mutex::default(),
        };

        assert!(accepted.add(&signed_at(99), 100).is_err());
        assert!(accepted.add(&signed_at(100), 100).is_ok());
    }

    #[test]
    fn a_clock_set_back_after_the_start_does_not_refuse_calls_for_long() {
        let accepted = AcceptedCalls {
            since: 3600,
            started: Instant::now()
                .checked_sub(EARLIER_CALLS_USABLE_FOR)
                .unwrap(),
            usable_until: Mutex::default(),
        };

        assert!(accepted.add(&signed_at(70), 70).is_ok());
    }

    fn signed_at(signed_at: u64) -> Checked {
        Checked {
            origin: Origin {
                chat: "chat-1".to_owned(),
                group: None,
                agent: "Release captain".to_owned(),
                approved: false,
            },
            key_id: "key".to_owned(),
            id: "call".to_owned(),
            signed_at,
            usable_until: signed_at + 65,
        }
    }

    fn call(tool: &str, arguments: Value, signature: Option<&str>) -> Value {
        json!({
            "name": tool,
            "arguments": arguments,
            "_meta": { "mycelium/call": signature },
        })
    }

    #[tokio::test]
    async fn only_a_call_signed_for_this_tool_and_arguments_runs_and_only_once() {
        let tools = Arc::new(Counting::default());
        let (runtime, app, atlas) = start(tools.clone());
        let caller = caller();
        let arguments = json!({ "duty": 1 });
        let signature = sign_call(&app, &caller, "read_duty", &arguments);
        let for_another_app = sign_call(&AppId::new("memories"), &caller, "read_duty", &arguments);
        let mut agent = runtime.open_tools(&app, &atlas).await;

        for refused in [
            call("read_duty", arguments.clone(), None),
            call("read_duty", arguments.clone(), Some("a.b.c")),
            call("read_duty", arguments.clone(), Some(&for_another_app)),
            call("read_duty", json!({ "duty": 2 }), Some(&signature)),
            call("list_duties", arguments.clone(), Some(&signature)),
        ] {
            let error = agent.request("tools/call", refused).await.unwrap_err();
            assert!(error.contains("did not sign"), "{error}");
        }

        assert_eq!(tools.0.load(Ordering::Relaxed), 0);

        let signed = call("read_duty", arguments, Some(&signature));
        agent.request("tools/call", signed.clone()).await.unwrap();
        let mut another_channel = runtime.open_tools(&app, &atlas).await;
        for channel in [&mut agent, &mut another_channel] {
            let error = channel.request("tools/call", signed.clone()).await;
            assert!(error.unwrap_err().contains("already made"));
        }

        assert_eq!(tools.0.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_result_has_the_keys_that_runtime_reads() {
        let (runtime, app, atlas) = start(Arc::default());
        let mut agent = runtime.open_tools(&app, &atlas).await;
        let ask = signed(&app, &caller(), json!({ "do": "ask" }));

        let asks = agent.request("tools/call", ask).await.unwrap();
        assert_eq!(asks["isError"], true);
        assert_eq!(asks["_meta"], json!({ "mycelium/ask_first": true }));

        let done = agent
            .request("tools/call", signed(&app, &caller(), json!({})))
            .await;
        let done = done.unwrap();
        assert_eq!(done["_meta"], json!({ "mycelium/note": "Read 1 duty" }));

        let listed = agent.request("tools/list", json!({})).await.unwrap();
        let meta = &listed["tools"][0]["_meta"];
        assert_eq!(*meta, json!({ "mycelium/kind": "read" }));
        let meta = &listed["tools"][1]["_meta"];
        assert_eq!(
            *meta,
            json!({ "mycelium/kind": "read", "mycelium/only_for": ["duties"] })
        );
    }

    #[tokio::test]
    async fn an_approval_outside_the_signature_does_not_count() {
        let (runtime, app, atlas) = start(Arc::default());
        let mut agent = runtime.open_tools(&app, &atlas).await;
        let mut ask = signed(&app, &caller(), json!({ "do": "ask" }));
        ask["_meta"]["mycelium/approved"] = json!(true);
        ask["_meta"]["approved"] = json!(true);

        let asks = agent.request("tools/call", ask).await.unwrap();

        assert_eq!(asks["_meta"], json!({ "mycelium/ask_first": true }));
    }

    #[tokio::test]
    async fn a_call_that_does_not_end_holds_up_no_other_on_its_channel() {
        let (runtime, app, atlas) = start(Arc::default());
        let mut agent = runtime.open_tools(&app, &atlas).await;
        let endless = signed(&app, &caller(), json!({ "do": "never end" }));

        agent.begin("tools/call", endless).await;

        let next = signed(&app, &caller(), json!({}));
        assert!(agent.request("tools/call", next).await.is_ok());
    }

    #[tokio::test]
    async fn a_tool_that_panics_answers_that_it_failed() {
        let (runtime, app, atlas) = start(Arc::default());
        let mut agent = runtime.open_tools(&app, &atlas).await;
        let panics = signed(&app, &caller(), json!({ "do": "panic" }));

        let failed = agent.request("tools/call", panics).await.unwrap();

        assert_eq!(failed["isError"], true);
    }

    #[tokio::test]
    async fn serving_ends_when_the_server_closes_the_channel_itself() {
        let runtime = pretend();
        let atlas = runtime.add_machine("atlas", Role::ControlPlane);
        let app = AppId::new("swarm");
        let (server, mut messages) = runtime.start_server(&app, &atlas);
        let serve = async {
            let channel: ChannelId = loop {
                let message = messages.recv().await.unwrap();
                if let FromServer::App(Event::ChannelOpened { channel, .. }) = message {
                    break channel;
                }
            };
            let served = server.clone();
            let serving = tokio::spawn(async move {
                served
                    .serve_tools(channel, Arc::new(Counting::default()))
                    .await;
            });
            (channel, serving)
        };
        let (_agent, (channel, serving)) = tokio::join!(runtime.open_tools(&app, &atlas), serve);

        let close = app::Command::CloseChannel { channel };
        server.request(Command::App(close)).await.unwrap();

        serving.await.unwrap();
    }
}
