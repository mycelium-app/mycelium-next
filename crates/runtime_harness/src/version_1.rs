//! Makes an agent that speaks ACP version 1 look like one that speaks version 2.

use runtime_protocol::raw::RawJson;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use similar::TextDiff;

use crate::{conversation::Record, usage};

const QUOTA_EXCEEDED: i64 = -32003;

/// What has to be remembered to translate the next message.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Version1 {
    prompt: Option<String>,
    session: Value,
    /// Version 1 agents may leave out which message a chunk belongs to.
    speaking: Option<Speaking>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Speaking {
    kind: String,
    message: String,
}

/// Turns a message for the agent into version 1.
pub(crate) fn to_agent(message: &RawJson) -> serde_json::Result<RawJson> {
    let mut message: Value = message.read()?;
    let method = message["method"].as_str().unwrap_or_default().to_owned();
    if let Some(params) = message.get_mut("params").and_then(Value::as_object_mut) {
        match method.as_str() {
            "initialize" => {
                params.insert("protocolVersion".to_owned(), json!(1));
                rename(params, "info", "clientInfo");
                rename(params, "capabilities", "clientCapabilities");
            }
            "session/new" | "session/resume" => {
                let servers = params.entry("mcpServers").or_insert_with(|| json!([]));
                each(servers, mcp_server);
            }
            "session/prompt" => {
                params.remove("idempotencyKey");
            }
            "session/set_config_option" => {
                params.remove("type");
            }
            _ => {}
        }
    }

    RawJson::of(&message)
}

impl Version1 {
    /// What the record would have been with an agent that speaks version 2.
    /// `entry` is its place in the journal.
    pub fn read(&mut self, entry: u64, record: Record) -> Vec<Record> {
        match record {
            Record::Input(line) => {
                let message = serde_json::from_str::<Value>(&line);
                let mut records = vec![Record::Input(line)];
                if let Ok(message) = message
                    && message["method"] == "session/prompt"
                {
                    records.extend(self.accept(&message).into_iter().map(output));
                }

                records
            }
            Record::Output(line) => match serde_json::from_str(&line) {
                Ok(message) => self
                    .translate(entry, message)
                    .map(output)
                    .into_iter()
                    .collect(),
                Err(_) => Vec::new(),
            },
            Record::Exited { .. } => vec![record],
        }
    }

    /// The agent has a prompt whose turn has not ended. Its answer is what ends
    /// the turn, so it can only have one.
    pub fn is_in_a_turn(&self) -> bool {
        self.prompt.is_some()
    }

    /// Version 1 answers a prompt when the turn ends. Version 2 answers it when
    /// the agent has it, and says that it is running.
    fn accept(&mut self, request: &Value) -> [Value; 3] {
        let id = request["id"].as_str().unwrap_or_default();
        let session = &request["params"]["sessionId"];
        self.prompt = Some(id.to_owned());
        self.session = session.clone();
        self.speaking = None;
        [
            json!({ "jsonrpc": "2.0", "id": id, "result": { "messageId": id } }),
            update(
                session,
                json!({
                    "sessionUpdate": "user_message", "messageId": id,
                    "content": request["params"]["prompt"],
                }),
            ),
            update(
                session,
                json!({ "sessionUpdate": "state_update", "state": "running" }),
            ),
        ]
    }

    fn translate(&mut self, entry: u64, mut message: Value) -> Option<Value> {
        let method = message["method"].as_str().map(str::to_owned);
        match method.as_deref() {
            Some("session/update") => {
                let update = message.pointer_mut("/params/update")?;
                self.translate_update(entry, update)?;
            }
            Some("session/request_permission") => {
                let params = message.get_mut("params")?.as_object_mut()?;
                translate_permission(params);
            }
            Some("elicitation/create") => {
                if let Some(Value::Object(form)) = message.pointer_mut("/params/requestedSchema") {
                    form.entry("type").or_insert_with(|| json!("object"));
                    form.entry("properties").or_insert_with(|| json!({}));
                }
            }
            Some(_) => {}
            None if self.prompt.is_some() && message["id"].as_str() == self.prompt.as_deref() => {
                self.prompt = None;
                return Some(self.end_turn(&message));
            }
            None => translate_answer(&mut message),
        }

        Some(message)
    }

    fn end_turn(&self, answer: &Value) -> Value {
        let mut state = json!({ "sessionUpdate": "state_update", "state": "idle" });
        match answer.get("error") {
            Some(error) => {
                let mut error = error.clone();
                if usage::means_used_up(&error.to_string()) {
                    error["code"] = json!(QUOTA_EXCEEDED);
                }

                state["stopReason"] = json!("error");
                state["error"] = error;
            }
            None => {
                state["stopReason"] = answer["result"]["stopReason"].clone();
                if let Some(usage) = answer.pointer("/result/usage") {
                    state["usage"] = usage.clone();
                }
            }
        }

        update(&self.session, state)
    }

    /// `None` if version 2 has nothing like it.
    pub(crate) fn translate_update(&mut self, entry: u64, update: &mut Value) -> Option<()> {
        let kind = update["sessionUpdate"].as_str()?.to_owned();
        if !kind.ends_with("_chunk") && kind != "usage_update" {
            self.speaking = None;
        }

        match kind.as_str() {
            "agent_message_chunk" | "agent_thought_chunk" => {
                if update["messageId"].is_null() {
                    update["messageId"] = json!(self.message_of(entry, &kind));
                } else {
                    self.speaking = None;
                }
            }
            "tool_call" | "tool_call_update" => {
                update["sessionUpdate"] = json!("tool_call_update");
                translate_tool_call(update);
            }
            "plan" => {
                let entries = update["entries"].take();
                *update = json!({
                    "sessionUpdate": "plan_update",
                    "plan": { "type": "items", "planId": "plan", "entries": entries },
                });
            }
            "available_commands_update" => each(&mut update["availableCommands"], |command| {
                command.insert("type".to_owned(), json!("command"));
                if let Some(Value::Object(input)) = command.get_mut("input") {
                    input.insert("type".to_owned(), json!("text"));
                }
            }),
            "config_option_update" => each(&mut update["configOptions"], config_option),
            "user_message_chunk" | "current_mode_update" => return None,
            _ => {}
        }

        Some(())
    }

    fn message_of(&mut self, entry: u64, kind: &str) -> String {
        if let Some(speaking) = &self.speaking
            && speaking.kind == kind
        {
            return speaking.message.clone();
        }

        let turn = self.prompt.as_deref().unwrap_or("outside");
        let message = format!("{turn}:{entry}");
        self.speaking = Some(Speaking {
            kind: kind.to_owned(),
            message: message.clone(),
        });
        message
    }
}

fn translate_answer(message: &mut Value) {
    let Some(result) = message.get_mut("result").and_then(Value::as_object_mut) else {
        return;
    };
    if result.get("protocolVersion") == Some(&json!(1)) {
        result.insert("protocolVersion".to_owned(), json!(2));
        rename(result, "agentInfo", "info");
        result
            .entry("info")
            .or_insert_with(|| json!({ "name": "unknown", "version": "unknown" }));
        let old = result.remove("agentCapabilities").unwrap_or_default();
        let mut session = Map::new();
        if let Some(delete) = old.pointer("/sessionCapabilities/delete") {
            session.insert("delete".to_owned(), delete.clone());
        }

        if old.pointer("/promptCapabilities/image") == Some(&json!(true)) {
            session.insert("prompt".to_owned(), json!({ "image": {} }));
        }

        result.insert("capabilities".to_owned(), json!({ "session": session }));
        result.remove("authMethods");
    }

    match result.get_mut("configOptions") {
        Some(Value::Null) => {
            result.remove("configOptions");
        }
        Some(options) => each(options, config_option),
        None => {}
    }
}

fn translate_permission(params: &mut Map<String, Value>) {
    let mut call = params.remove("toolCall").unwrap_or_default();
    translate_tool_call(&mut call);
    let title = call["title"].as_str().unwrap_or("Use a tool").to_owned();
    params.insert("title".to_owned(), json!(title));
    let subject = json!({ "type": "tool_call", "toolCall": call });
    params.insert("subject".to_owned(), subject);
}

fn translate_tool_call(call: &mut Value) {
    each(&mut call["content"], |content| {
        if content.get("type") != Some(&json!("diff")) {
            return;
        }

        let path = content.remove("path").unwrap_or_default();
        let old = content.remove("oldText").unwrap_or_default();
        let new = content.remove("newText").unwrap_or_default();
        let operation = if old.is_null() { "add" } else { "modify" };
        let patch = patch(&path, &old, &new);
        content.insert(
            "changes".to_owned(),
            json!([{ "operation": operation, "path": path }]),
        );
        content.insert(
            "patch".to_owned(),
            json!({ "format": "git_patch", "text": patch }),
        );
    });
    if call["content"].is_null()
        && let Some(call) = call.as_object_mut()
    {
        call.remove("content");
    }
}

fn patch(path: &Value, old: &Value, new: &Value) -> String {
    let path = path.as_str().unwrap_or_default();
    let (added, before) = match old.as_str() {
        Some(_) => ("", path),
        None => ("new file mode 100644\n", "/dev/null"),
    };
    let old = old.as_str().unwrap_or_default();
    let new = new.as_str().unwrap_or_default();
    let changes = TextDiff::from_lines(old, new);
    let changes = changes.unified_diff().header(before, path).to_string();
    format!("diff --git {path} {path}\n{added}{changes}")
}

fn config_option(option: &mut Map<String, Value>) {
    rename(option, "id", "configId");
    if let Some(choices) = option.get_mut("options") {
        each(choices, |choice| rename(choice, "group", "groupId"));
    }
}

fn mcp_server(server: &mut Map<String, Value>) {
    let lists: &[&str] = match server.get("type").and_then(Value::as_str) {
        Some("stdio") => {
            server.remove("type");
            &["args", "env"]
        }
        _ => &["headers"],
    };
    for list in lists {
        server.entry(*list).or_insert_with(|| json!([]));
    }
}

fn each(list: &mut Value, change: impl Fn(&mut Map<String, Value>)) {
    let items = list.as_array_mut().into_iter().flatten();
    items.filter_map(Value::as_object_mut).for_each(change);
}

fn rename(object: &mut Map<String, Value>, from: &str, to: &str) {
    if let Some(value) = object.remove(from) {
        object.insert(to.to_owned(), value);
    }
}

fn update(session: &Value, update: Value) -> Value {
    json!({
        "jsonrpc": "2.0", "method": "session/update",
        "params": { "sessionId": session, "update": update },
    })
}

fn output(message: Value) -> Record {
    Record::Output(message.to_string())
}
