//! Turns what an agent says in ACP version 2 into version 1.

use std::collections::{HashMap, HashSet};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use runtime_protocol::{id::Position, log::TurnOutcome, raw::RawJson};
use serde_json::{Map, Value, json};

use crate::{app::Failure, session::turn_failure};

type Object = Map<String, Value>;
/// IDs are only unique within their session.
type Key = (String, String);

/// The optional parts of version 1 that the app understands.
#[derive(Clone, Copy)]
pub struct Abilities {
    plans: bool,
    subagents: bool,
    notices: bool,
    compaction: bool,
    switches: bool,
}

impl Abilities {
    pub fn read(capabilities: &Value) -> Self {
        Self {
            plans: capabilities["plan"].is_object(),
            subagents: capabilities["subagents"].is_object(),
            notices: capabilities["session"]["notices"].is_object(),
            compaction: capabilities["session"]["compaction"].is_object(),
            switches: capabilities["session"]["configOptions"]["boolean"].is_object(),
        }
    }
}

/// Remembers what was sent, because version 1 replaces whole fields where
/// version 2 adds to them.
pub struct Translator {
    abilities: Abilities,
    messages: HashSet<Key>,
    tool_calls: HashMap<Key, ToolCall>,
    terminals: HashMap<Key, Terminal>,
    usage: HashMap<String, Object>,
    compactions: HashMap<Key, Value>,
}

#[derive(Default)]
struct ToolCall {
    content: Vec<Value>,
}

#[derive(Default)]
struct Terminal {
    command: Option<String>,
    output: Vec<u8>,
}

impl Translator {
    pub fn new(abilities: Abilities) -> Self {
        Self {
            abilities,
            messages: HashSet::new(),
            tool_calls: HashMap::new(),
            terminals: HashMap::new(),
            usage: HashMap::new(),
            compactions: HashMap::new(),
        }
    }

    pub fn understands_notices(&self) -> bool {
        self.abilities.notices
    }

    /// Starts again, for a chat whose log is read from its start again.
    pub fn forget(&mut self) {
        *self = Self::new(self.abilities);
    }

    pub fn user_message(&self, message: &str, content: &RawJson) -> Vec<Value> {
        let blocks: Vec<Value> = content.read().unwrap_or_default();
        chunks("user_message_chunk", message, blocks)
    }

    pub fn update(&mut self, session: &str, is_subagent: bool, mut update: Object) -> Vec<Value> {
        if is_subagent && !self.abilities.subagents {
            return Vec::new();
        }

        let kind = text(&update, "sessionUpdate");
        match kind.as_str() {
            // The user's messages come from Runtime's own events.
            "user_message" | "user_message_chunk" if !is_subagent => Vec::new(),
            "user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk" => {
                let message = text(&update, "messageId");
                self.messages.insert((session.to_owned(), message));
                let known = update.get("content").is_some_and(is_known_content);
                known.then(|| update.into()).into_iter().collect()
            }
            "user_message" | "agent_message" | "agent_thought" => {
                let message = text(&update, "messageId");
                let blocks = list(&mut update, "content");
                let key = (session.to_owned(), message.clone());
                if blocks.is_empty() || !self.messages.insert(key) {
                    return Vec::new();
                }

                chunks(&format!("{kind}_chunk"), &message, blocks)
            }
            "tool_call_update" => vec![self.tool_call(session, update)],
            "tool_call_content_chunk" => {
                let id = text(&update, "toolCallId");
                let Some(content) = update.remove("content") else {
                    return Vec::new();
                };
                let key = (session.to_owned(), id.clone());
                let mut all = match self.tool_calls.get(&key) {
                    Some(call) => call.content.clone(),
                    None => Vec::new(),
                };
                all.push(content);
                let update = json!({ "toolCallId": id, "content": all });
                let Value::Object(update) = update else {
                    return Vec::new();
                };
                vec![self.tool_call(session, update)]
            }
            "terminal_update" => self.terminal(session, &update),
            "terminal_output_chunk" => {
                let key = (session.to_owned(), text(&update, "terminalId"));
                let data = STANDARD.decode(text(&update, "data"));
                let terminal = self.terminals.entry(key).or_default();
                terminal.output.extend(data.unwrap_or_default());
                Vec::new()
            }
            "plan_update" | "plan_removed" if self.abilities.plans => vec![update.into()],
            "plan_update" => {
                let entries = update.get("plan").and_then(|plan| plan.get("entries"));
                let plan =
                    entries.map(|entries| json!({ "sessionUpdate": "plan", "entries": entries }));
                plan.into_iter().collect()
            }
            "plan_removed" => vec![json!({ "sessionUpdate": "plan", "entries": [] })],
            "available_commands_update" => {
                let mut commands = list(&mut update, "availableCommands");
                commands.retain(|command| command["type"] == "command");
                update.insert("availableCommands".to_owned(), commands.into());
                vec![update.into()]
            }
            "config_option_update" => {
                let options = self.options(list(&mut update, "configOptions"));
                update.insert("configOptions".to_owned(), options.into());
                vec![update.into()]
            }
            "usage_update" => {
                let usage = self.usage.entry(session.to_owned()).or_default();
                usage.extend(update);
                usage.retain(|_, value| !value.is_null());
                let is_complete = ["used", "size"]
                    .iter()
                    .all(|name| usage.contains_key(*name));
                is_complete
                    .then(|| usage.clone().into())
                    .into_iter()
                    .collect()
            }
            "compaction_update" if self.abilities.compaction => {
                let key = (session.to_owned(), text(&update, "compactionId"));
                let status = update
                    .get("status")
                    .filter(|status| !status.is_null())
                    .cloned()
                    .or_else(|| self.compactions.get(&key).cloned())
                    .unwrap_or_else(|| "in_progress".into());
                self.compactions.insert(key, status.clone());
                update.insert("status".to_owned(), status);
                vec![update.into()]
            }
            "compaction_summary_chunk" if self.abilities.compaction => vec![update.into()],
            "notice" if self.abilities.notices => vec![update.into()],
            "subagent_update" | "session_message" | "session_message_chunk"
                if self.abilities.subagents =>
            {
                vec![update.into()]
            }
            "session_info_update" => vec![update.into()],
            // Version 1 has no place for the rest.
            _ => Vec::new(),
        }
    }

    pub fn options(&self, mut options: Vec<Value>) -> Vec<Value> {
        options.retain(|option| match option["type"].as_str() {
            Some("select") => true,
            Some("boolean") => self.abilities.switches,
            _ => false,
        });
        for option in options.iter_mut().filter_map(Value::as_object_mut) {
            rename(option, "configId", "id");
            let choices = option.get_mut("options").and_then(Value::as_array_mut);
            for group in choices.into_iter().flatten() {
                if let Some(group) = group.as_object_mut() {
                    rename(group, "groupId", "group");
                }
            }
        }

        options
    }

    pub fn permission(&mut self, position: Position, params: &RawJson) -> RawJson {
        let Ok(mut params) = params.read::<Object>() else {
            return params.clone();
        };
        let session = text(&params, "sessionId");
        let title = text(&params, "title");
        let description = text(&params, "description");
        let mut subject = match params.remove("subject") {
            Some(Value::Object(subject)) => subject,
            _ => Object::new(),
        };
        let mut call = match subject.remove("toolCall") {
            Some(Value::Object(call)) => self.call_fields(&session, call),
            _ => {
                let id = match text(&subject, "toolCallId") {
                    id if id.is_empty() => format!("permission-{}", position.0),
                    id => id,
                };
                let mut call = Object::new();
                call.insert("toolCallId".to_owned(), id.into());
                call.insert("status".to_owned(), "pending".into());
                call
            }
        };
        let mut content = list(&mut call, "content");
        let command = text(&subject, "command");
        if !command.is_empty() {
            call.insert("kind".to_owned(), "execute".into());
            content.push(text_content(&fenced("", &command)));
        }

        if !description.is_empty() {
            content.push(text_content(&description));
        }

        if !content.is_empty() {
            call.insert("content".to_owned(), content.into());
        }

        call.insert("title".to_owned(), title.into());
        let mut options = list(&mut params, "options");
        options.retain(|option| {
            let kind = option["kind"].as_str().unwrap_or_default();
            matches!(
                kind,
                "allow_once" | "allow_always" | "reject_once" | "reject_always"
            )
        });
        let request = json!({ "sessionId": session, "toolCall": call, "options": options });
        RawJson::of(&request).expect("a JSON value is valid JSON")
    }

    fn tool_call(&mut self, session: &str, update: Object) -> Value {
        let key = (session.to_owned(), text(&update, "toolCallId"));
        let is_new = !self.tool_calls.contains_key(&key);
        let call = self.tool_calls.entry(key).or_default();
        if let Some(content) = update.get("content") {
            call.content = content.as_array().cloned().unwrap_or_default();
        }

        let mut fields = self.call_fields(session, update);
        let kind = if is_new {
            let name = text(&fields, "name");
            let title = if name.is_empty() { "Tool call" } else { &name };
            fields.entry("title").or_insert_with(|| title.into());
            "tool_call"
        } else {
            "tool_call_update"
        };
        fields.insert("sessionUpdate".to_owned(), kind.into());
        fields.into()
    }

    /// The fields of a version 2 tool call as version 1 names them.
    fn call_fields(&self, session: &str, mut call: Object) -> Object {
        call.remove("capabilities");
        for name in ["content", "locations"] {
            if call.get(name).is_some_and(Value::is_null) {
                call.insert(name.to_owned(), json!([]));
            }
        }

        call.retain(|_, value| !value.is_null());
        if let Some(status) = call.get_mut("status") {
            let known = match status.as_str().unwrap_or_default() {
                "pending" => "pending",
                "completed" => "completed",
                "failed" | "cancelled" => "failed",
                _ => "in_progress",
            };
            *status = known.into();
        }

        if let Some(Value::Array(content)) = call.remove("content") {
            let content: Vec<Value> = content
                .into_iter()
                .filter_map(|item| self.call_content(session, item))
                .collect();
            call.insert("content".to_owned(), content.into());
        }

        call
    }

    fn call_content(&self, session: &str, item: Value) -> Option<Value> {
        match item["type"].as_str()? {
            "content" => is_known_content(&item["content"]).then_some(item),
            "diff" => Some(text_content(&diff(&item))),
            "terminal" => {
                let id = item["terminalId"].as_str()?.to_owned();
                let terminal = self.terminals.get(&(session.to_owned(), id))?;
                Some(text_content(&terminal.show()))
            }
            "session" if self.abilities.subagents => Some(item),
            _ => None,
        }
    }

    /// Version 1 has no terminals of the agent's own, so their output is shown
    /// as text in the tool calls that refer to them.
    fn terminal(&mut self, session: &str, update: &Object) -> Vec<Value> {
        let id = text(update, "terminalId");
        let key = (session.to_owned(), id.clone());
        let terminal = self.terminals.entry(key).or_default();
        if let Some(command) = update.get("command") {
            terminal.command = command.as_str().map(str::to_owned);
        }

        if let Some(output) = update.get("output") {
            let data = output["data"].as_str().unwrap_or_default();
            terminal.output = STANDARD.decode(data).unwrap_or_default();
        }

        let has_news = ["command", "output", "exitStatus"]
            .iter()
            .any(|name| update.contains_key(*name));
        if !has_news {
            return Vec::new();
        }

        let refers = |item: &Value| item["type"] == "terminal" && item["terminalId"] == *id;
        self.tool_calls
            .iter()
            .filter(|((owner, _), call)| owner == session && call.content.iter().any(refers))
            .map(|((_, call_id), call)| {
                let content: Vec<Value> = call
                    .content
                    .iter()
                    .filter_map(|item| self.call_content(session, item.clone()))
                    .collect();
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call_id,
                    "content": content,
                })
            })
            .collect()
    }
}

impl Terminal {
    fn show(&self) -> String {
        let output = String::from_utf8_lossy(&self.output);
        let command = self
            .command
            .as_ref()
            .map(|command| format!("$ {command}\n"))
            .unwrap_or_default();
        fenced("", &format!("{command}{output}"))
    }
}

/// The answer to `session/prompt`, which version 1 gives when the turn ends.
pub fn prompt_result(outcome: &TurnOutcome) -> Result<Value, Failure> {
    if let Some(failure) = turn_failure(outcome) {
        return Err(failure);
    }

    let reason = match outcome {
        TurnOutcome::Stopped => "cancelled",
        TurnOutcome::CutShort { reason } => match reason.as_str() {
            "max_tokens" => "max_tokens",
            "max_turn_requests" => "max_turn_requests",
            "refusal" => "refusal",
            _ => "end_turn",
        },
        _ => "end_turn",
    };
    Ok(json!({ "stopReason": reason }))
}

fn chunks(kind: &str, message: &str, blocks: Vec<Value>) -> Vec<Value> {
    blocks
        .into_iter()
        .filter(is_known_content)
        .map(|block| json!({ "sessionUpdate": kind, "messageId": message, "content": block }))
        .collect()
}

fn is_known_content(block: &Value) -> bool {
    let kind = block["type"].as_str().unwrap_or_default();
    matches!(
        kind,
        "text" | "image" | "audio" | "resource_link" | "resource"
    )
}

fn rename(fields: &mut Object, from: &str, to: &str) {
    if let Some(value) = fields.remove(from) {
        fields.insert(to.to_owned(), value);
    }
}

fn text(fields: &Object, name: &str) -> String {
    let value = fields.get(name).and_then(Value::as_str);
    value.unwrap_or_default().to_owned()
}

fn list(fields: &mut Object, name: &str) -> Vec<Value> {
    match fields.remove(name) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

fn text_content(text: &str) -> Value {
    json!({ "type": "content", "content": { "type": "text", "text": text } })
}

/// A code block whose fence is longer than any in the text.
fn fenced(language: &str, text: &str) -> String {
    let longest = text
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{language}\n{}\n{fence}", text.trim_end())
}

fn diff(item: &Value) -> String {
    if let Some(patch) = item["patch"]["text"].as_str() {
        return fenced("diff", patch);
    }

    let changes = item["changes"].as_array().cloned().unwrap_or_default();
    let lines: Vec<String> = changes
        .iter()
        .map(|change| {
            let operation = change["operation"].as_str().unwrap_or("change");
            let path = change["path"].as_str().unwrap_or_default();
            format!("{operation} {path}")
        })
        .collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_usage_of_a_subagent_does_not_complete_that_of_its_parent() {
        let abilities = Abilities::read(&json!({ "subagents": {} }));
        let mut translator = Translator::new(abilities);
        let mut usage = |session, is_subagent, name: &str| {
            let mut update = Object::new();
            update.insert("sessionUpdate".to_owned(), "usage_update".into());
            update.insert(name.to_owned(), 5.into());
            translator.update(session, is_subagent, update)
        };

        assert!(usage("parent", false, "size").is_empty());
        assert!(usage("child", true, "used").is_empty());
        assert_eq!(usage("parent", false, "used").len(), 1);
    }
}
