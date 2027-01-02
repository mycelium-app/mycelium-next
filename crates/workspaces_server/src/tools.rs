//! What agents can do with Workspaces.

use std::path::Path;

use runtime_client::app::{BoxFuture, Caller, Tool, ToolError, ToolOutput, Tools};
use runtime_protocol::{
    app::Kind,
    command::{ChatSummary, Command, Reply},
    id::{ChatId, GroupId, HarnessId, PromptId, Tag},
    log::Status,
    raw::RawJson,
    settings::{Group, SettingId},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use workspaces_protocol::{
    ASSISTANT_TAG, STARTED, TAG,
    message::{Request, StartWorkspace},
    record::{
        AssistantId, Flag, Goal, GoalState, Key, Repeats, Schedule, ScheduleId, Secret, Step,
        StepState, Todo, TodoState, Walkthrough, WalkthroughScope, WalkthroughSection, Work,
        Workflow, WorkflowId, WorkflowState, Workspace,
    },
};

use crate::{
    assistants::check_name,
    desktop::{self, LONGEST_TEXT, LONGEST_WAIT, MOST_ACTIONS},
    problem::Problem,
    server::Server,
    window::{folder_of, has_own_folder, starts_only_own_folders},
    workflows::shorten,
};

const MOST_TODOS: usize = 100;
const MOST_STEPS: usize = 30;
const LONGEST_LINE: usize = 500;
const LONGEST_ANSWER: usize = 30_000;

pub struct AgentTools {
    server: Server,
}

impl AgentTools {
    pub fn new(server: Server) -> Self {
        Self { server }
    }
}

impl Tools for AgentTools {
    fn list(&self) -> Vec<Tool> {
        tools()
    }

    fn call(
        &self,
        caller: Caller,
        tool: String,
        arguments: RawJson,
    ) -> BoxFuture<'_, Result<ToolOutput, ToolError>> {
        Box::pin(async move {
            let answered = self.answer(&caller, &tool, &arguments).await;
            answered.map_err(|problem| ToolError::Failed(problem.to_string()))
        })
    }
}

fn tools() -> Vec<Tool> {
    let text = |description: &str| json!({ "type": "string", "description": description });
    let object = |properties: Value, required: &[&str]| json!({ "type": "object", "properties": properties, "required": required });
    let nothing = || object(json!({}), &[]);
    let entries = [
        (
            "set_todos",
            "Change the to-do list",
            "Replaces this chat's to-do list, which the person sees above the message box. Send \
             the whole list each time. Keep one item current while you work.",
            Kind::Own,
            object(
                json!({ "todos": { "type": "array", "maxItems": MOST_TODOS, "items": object(
                    json!({
                        "text": text("What to do, in a few words"),
                        "state": { "type": "string", "enum": ["open", "current", "done"] },
                    }),
                    &["text", "state"],
                ) } }),
                &["todos"],
            ),
        ),
        (
            "read_todos",
            "Read the to-do list",
            "This chat's to-do list.",
            Kind::Read,
            nothing(),
        ),
        (
            "get_goal",
            "Read the goal",
            "The goal a person set for this chat, its limits and what it used so far.",
            Kind::Read,
            nothing(),
        ),
        (
            "report_goal",
            "Report the goal",
            "Ends the goal of this chat: `done` when it is met, or `blocked` when you cannot go \
             on without the person.",
            Kind::Own,
            object(
                json!({
                    "outcome": { "type": "string", "enum": ["done", "blocked"] },
                    "message": text("How it was met, or what you need"),
                }),
                &["outcome", "message"],
            ),
        ),
        (
            "flag_for_person",
            "Ask a person to look",
            "Puts this chat under Needs you with a message. Use it only when a person has to do \
             or decide something.",
            Kind::Own,
            object(
                json!({ "message": text("What you need from the person") }),
                &["message"],
            ),
        ),
        (
            "request_secret",
            "Ask for a secret",
            "Asks the person for a value that you must not see in the chat, such as a token. It \
             is in your environment from the next turn, and you get a message then. Only for \
             assistants.",
            Kind::Own,
            object(
                json!({
                    "name": text("The environment variable, such as SITE_TOKEN"),
                    "reason": text("What you need it for"),
                }),
                &["name", "reason"],
            ),
        ),
        (
            "write_walkthrough",
            "Write a walkthrough",
            "Explains a change to the person in the order to read it: sections with steps, and \
             the parts of the diff that each step is about. Mark one step as the key change. It \
             replaces the walkthrough before.",
            Kind::Own,
            object(
                json!({
                    "scope": {
                        "description": "\"uncommitted\", \"staged\", {\"commit\": \"<id>\"} or \
                                        {\"branch\": \"<the branch to compare with>\"}",
                        "anyOf": [{ "type": "string" }, { "type": "object" }],
                    },
                    "sections": { "type": "array", "items": object(
                        json!({
                            "title": text("What the steps have in common"),
                            "steps": { "type": "array", "items": object(
                                json!({
                                    "title": text("One line"),
                                    "text": text("What changed and why"),
                                    "is_key": { "type": "boolean" },
                                    "changes": { "type": "array", "items": object(
                                        json!({
                                            "path": text("From the top of the repository"),
                                            "hunks": {
                                                "type": "array",
                                                "items": { "type": "integer", "minimum": 0 },
                                                "description": "Which hunks of the file's diff, \
                                                                from 0. Leave out for all",
                                            },
                                        }),
                                        &["path"],
                                    ) },
                                }),
                                &["title", "text", "changes"],
                            ) },
                        }),
                        &["title", "steps"],
                    ) },
                }),
                &["scope", "sections"],
            ),
        ),
        (
            "propose_workflow",
            "Propose a workflow",
            "Proposes work for several agents. The person sees it in this chat and starts it. \
             Steps without a common order run at the same time. You get a message when it ends. In \
             a workspace that was started without a folder, name none: each step gets a new, empty \
             folder and sees of the others only their results.",
            Kind::Own,
            object(
                json!({
                    "title": text("What the whole workflow does"),
                    "steps": { "type": "array", "maxItems": MOST_STEPS, "items": object(
                        json!({
                            "key": text("A short name, unique in this workflow"),
                            "title": text("What the step does"),
                            "prompt": text(
                                "What its agent has to do. {{key}} stands for the result of that \
                                 step. Leave out for a step that waits for the person to approve",
                            ),
                            "folder": text("Inside this chat's folder. Leave out for that folder"),
                            "harness": text("The agent program, such as claude"),
                            "after": { "type": "array", "items": { "type": "string" },
                                "description": "Keys of earlier steps that have to be done first" },
                        }),
                        &["key", "title"],
                    ) },
                }),
                &["title", "steps"],
            ),
        ),
        (
            "read_workflow",
            "Read a workflow",
            "The steps of a workflow that this chat proposed, how each is doing and its result.",
            Kind::Read,
            object(json!({ "id": text("The workflow's ID") }), &["id"]),
        ),
        (
            "list_workspaces",
            "List workspaces",
            "The workspaces and assistants of this chat's group.",
            Kind::Read,
            nothing(),
        ),
        (
            "read_workspace",
            "Read a workspace",
            "The state of a workspace, its to-do list and the last answer of its agent.",
            Kind::Read,
            object(json!({ "id": text("The workspace's ID") }), &["id"]),
        ),
        (
            "start_workspace",
            "Start a workspace",
            "Starts an agent with a chat of its own, in this chat's group. The folder is this \
             chat's, the one of another workspace in the group, or inside one of them. A \
             workspace that was started without a folder names none: each one it starts gets a \
             new, empty folder.",
            Kind::Start,
            object(
                json!({
                    "message": text("What its agent has to do"),
                    "folder": text(
                        "The whole path. Leave out for this chat's folder. A chat that is not a \
                         workspace has to give it",
                    ),
                    "name": text("What the person sees in the list"),
                }),
                &["message"],
            ),
        ),
        (
            "send_to_workspace",
            "Send a message to a workspace",
            "Sends a message to the agent of another workspace in this chat's group.",
            Kind::Change,
            object(
                json!({ "id": text("The workspace's ID"), "message": text("The message") }),
                &["id", "message"],
            ),
        ),
        (
            "open_on_desktop",
            "Open a program on the desktop",
            "Opens a program with windows on this chat's own desktop, which a person can watch \
             and take over. It starts the desktop if none runs, and answers with a picture of it. \
             Only programs opened like this show there, and what a program leaves running in the \
             background ends with it.",
            Kind::Start,
            object(
                json!({
                    "command": { "type": "array", "minItems": 1, "items": { "type": "string" },
                        "description": "The program and its arguments, without a shell" },
                }),
                &["command"],
            ),
        ),
        (
            "look_at_desktop",
            "Look at the desktop",
            "A picture of this chat's desktop, with its size.",
            Kind::Read,
            nothing(),
        ),
        (
            "use_desktop",
            "Use the desktop",
            "Uses the mouse and the keyboard of this chat's desktop, one action after the other, \
             and answers with a picture of what it shows then. Positions are in pixels of the \
             desktop, from its top left. click takes x, y, and optionally button and times. move \
             takes x and y. drag takes x, y, to_x and to_y. scroll takes x, y and down. type \
             takes text, key takes keys, and wait takes seconds.",
            Kind::Own,
            object(
                json!({ "actions": { "type": "array", "minItems": 1, "maxItems": MOST_ACTIONS,
                    "items": object(
                        json!({
                            "do": { "type": "string",
                                "enum": ["click", "move", "drag", "scroll", "type", "key", "wait"] },
                            "x": { "type": "integer", "minimum": 0 },
                            "y": { "type": "integer", "minimum": 0 },
                            "to_x": { "type": "integer", "minimum": 0 },
                            "to_y": { "type": "integer", "minimum": 0 },
                            "button": { "type": "string", "enum": ["left", "middle", "right"] },
                            "times": { "type": "integer", "minimum": 1, "maximum": 3 },
                            "down": { "type": "integer", "minimum": -100, "maximum": 100,
                                "description": "Turns of the wheel. Below 0 scrolls up" },
                            "text": { "type": "string", "maxLength": LONGEST_TEXT },
                            "keys": text(
                                "Such as enter, ctrl+s or ctrl+shift+t. Also escape, tab, space, \
                                 backspace, delete, insert, home, end, pageup, pagedown, up, \
                                 down, left, right, menu, plus, f1 to f12, alt and super",
                            ),
                            "seconds": { "type": "integer", "minimum": 0, "maximum": LONGEST_WAIT },
                        }),
                        &["do"],
                    ) } }),
                &["actions"],
            ),
        ),
        (
            "list_schedules",
            "List schedules",
            "The schedules of this assistant.",
            Kind::Read,
            nothing(),
        ),
        (
            "add_schedule",
            "Add a schedule",
            "Sends this assistant a message again and again. Only for assistants.",
            Kind::Start,
            object(
                json!({
                    "name": text("What the person sees"),
                    "message": text("The message to send"),
                    "repeats": {
                        "description": "\"hourly\", \"daily\", \"weekdays\", {\"weekly\": 0 for \
                                        Monday to 6 for Sunday}, {\"monthly\": day from 1 to 31}, \
                                        or {\"once\": the day's midnight in UTC, in milliseconds \
                                        since 1970}",
                        "anyOf": [{ "type": "string" }, { "type": "object" }],
                    },
                    "time": text("In UTC, such as 09:00"),
                }),
                &["name", "message", "repeats", "time"],
            ),
        ),
        (
            "remove_own_schedule",
            "Remove a schedule",
            "Removes one of this assistant's schedules.",
            Kind::Own,
            object(json!({ "id": text("The schedule's ID") }), &["id"]),
        ),
    ];
    entries
        .into_iter()
        .filter_map(|(name, title, description, kind, arguments)| {
            let only_for: &[&str] = match name {
                "list_workspaces" | "read_workspace" | "send_to_workspace" | "start_workspace" => {
                    &[]
                }
                "request_secret" | "list_schedules" | "add_schedule" | "remove_own_schedule" => {
                    &[TAG, ASSISTANT_TAG]
                }
                _ => &[TAG],
            };
            Some(Tool {
                name: name.to_owned(),
                title: title.to_owned(),
                description: description.to_owned(),
                kind,
                arguments: RawJson::of(&arguments).ok()?,
                only_for: only_for.iter().map(|tag| Tag::new(*tag)).collect(),
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct SetTodos {
    todos: Vec<Todo>,
}

#[derive(Deserialize)]
struct ReportGoal {
    outcome: Outcome,
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Done,
    Blocked,
}

#[derive(Deserialize)]
struct Message {
    message: String,
}

#[derive(Deserialize)]
struct RequestSecret {
    name: String,
    reason: String,
}

#[derive(Deserialize)]
struct WriteWalkthrough {
    scope: WalkthroughScope,
    sections: Vec<WalkthroughSection>,
}

#[derive(Deserialize)]
struct ProposeWorkflow {
    title: String,
    steps: Vec<ProposedStep>,
}

#[derive(Deserialize)]
struct ProposedStep {
    key: String,
    title: String,
    prompt: Option<String>,
    folder: Option<String>,
    harness: Option<HarnessId>,
    #[serde(default)]
    after: Vec<String>,
}

#[derive(Deserialize)]
struct Named {
    id: String,
}

#[derive(Deserialize)]
struct Start {
    message: String,
    folder: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct SendMessage {
    id: String,
    message: String,
}

#[derive(Deserialize)]
struct AddSchedule {
    name: String,
    message: String,
    repeats: Repeats,
    time: String,
}

impl AgentTools {
    async fn answer(
        &self,
        caller: &Caller,
        tool: &str,
        arguments: &RawJson,
    ) -> Result<ToolOutput, Problem> {
        let is_only_for_workspaces = tools()
            .iter()
            .any(|known| known.name == tool && !known.only_for.is_empty());
        if is_only_for_workspaces && self.server.learn_chat(caller.chat).await.is_none() {
            return Err(Problem::other(
                "This works only in a chat of Mycelium Workspaces, because nothing else shows the \
                 result. Tell the person in your answer instead",
            ));
        }

        match tool {
            "set_todos" => self.set_todos(caller, read(arguments)?).await,
            "read_todos" => self.read_todos(caller).await,
            "get_goal" => self.get_goal(caller).await,
            "report_goal" => self.report_goal(caller, read(arguments)?).await,
            "flag_for_person" => self.flag(caller, read(arguments)?).await,
            "request_secret" => self.request_secret(caller, read(arguments)?).await,
            "write_walkthrough" => self.write_walkthrough(caller, read(arguments)?).await,
            "propose_workflow" => self.propose_workflow(caller, read(arguments)?).await,
            "read_workflow" => self.read_workflow(caller, read(arguments)?).await,
            "list_workspaces" => self.list_workspaces(caller),
            "read_workspace" => self.read_workspace(caller, read(arguments)?).await,
            "start_workspace" => self.start_workspace(caller, read(arguments)?).await,
            "send_to_workspace" => self.send_to_workspace(caller, read(arguments)?).await,
            "open_on_desktop" => {
                desktop::open_program(&self.server, caller.chat, read(arguments)?).await
            }
            "look_at_desktop" => desktop::look(&self.server, caller.chat).await,
            "use_desktop" => {
                desktop::use_desktop(&self.server, caller.chat, read(arguments)?).await
            }
            "list_schedules" => self.list_schedules(caller),
            "add_schedule" => self.add_schedule(caller, read(arguments)?).await,
            "remove_own_schedule" => self.remove_schedule(caller, read(arguments)?).await,
            _ => Err(Problem::other("There is no such tool")),
        }
    }

    async fn set_todos(&self, caller: &Caller, change: SetTodos) -> Result<ToolOutput, Problem> {
        let todos = change.todos;
        if todos.len() > MOST_TODOS {
            return Err(Problem::other("Keep the list to 100 items"));
        }

        if let Some(long) = todos.iter().find(|todo| todo.text.len() > LONGEST_LINE) {
            let start = shorten(&long.text, 40);
            return Err(Problem::other(format!("Shorten the item \"{start}\"")));
        }

        let key = Key::Todos(caller.chat);
        if todos.is_empty() {
            self.server.remove(caller.group, &[key]).await?;
        } else {
            self.server.put(caller.group, &key, &todos).await?;
        }

        let done = todos.iter().filter(|todo| todo.state == TodoState::Done);
        say(format!("Saved: {} of {} done", done.count(), todos.len()))
    }

    async fn read_todos(&self, caller: &Caller) -> Result<ToolOutput, Problem> {
        let todos: Option<Vec<Todo>> = self.find(caller.group, &Key::Todos(caller.chat)).await?;
        say_json(&todos.unwrap_or_default())
    }

    async fn get_goal(&self, caller: &Caller) -> Result<ToolOutput, Problem> {
        match self
            .find::<Goal>(caller.group, &Key::Goal(caller.chat))
            .await?
        {
            Some(goal) => say_json(&goal),
            None => say("This chat has no goal"),
        }
    }

    async fn report_goal(
        &self,
        caller: &Caller,
        report: ReportGoal,
    ) -> Result<ToolOutput, Problem> {
        let key = Key::Goal(caller.chat);
        if self.find::<Goal>(caller.group, &key).await?.is_none() {
            return Err(Problem::other("This chat has no goal"));
        }

        let state = match report.outcome {
            Outcome::Done => GoalState::Done(report.message),
            Outcome::Blocked => GoalState::Blocked(report.message),
        };
        self.server
            .set_goal_state(caller.group, caller.chat, state)
            .await?;
        say("Reported. You get no more messages about this goal")
    }

    async fn flag(&self, caller: &Caller, flag: Message) -> Result<ToolOutput, Problem> {
        let flag = Flag {
            message: not_empty(flag.message)?,
            at: self.server.now(),
        };
        self.server
            .put(caller.group, &Key::Flag(caller.chat), &flag)
            .await?;
        say("The person sees this chat under Needs you")
    }

    async fn request_secret(
        &self,
        caller: &Caller,
        request: RequestSecret,
    ) -> Result<ToolOutput, Problem> {
        let assistant = self.assistant(caller)?;
        check_name(&request.name)?;
        let secret = Secret::Wanted {
            reason: not_empty(request.reason)?,
            at: self.server.now(),
        };
        let key = Key::Secret(assistant, request.name.clone());
        self.server.put(caller.group, &key, &secret).await?;
        say(format!(
            "The person was asked for {}. End your turn now. You get a message when they answer",
            request.name
        ))
    }

    async fn write_walkthrough(
        &self,
        caller: &Caller,
        walkthrough: WriteWalkthrough,
    ) -> Result<ToolOutput, Problem> {
        let steps = walkthrough
            .sections
            .iter()
            .flat_map(|section| &section.steps);
        let keys = steps.clone().filter(|step| step.is_key).count();
        if steps.count() == 0 {
            return Err(Problem::other("Give at least one step"));
        }

        if keys != 1 {
            return Err(Problem::other("Mark exactly one step with is_key"));
        }

        let walkthrough = Walkthrough {
            scope: walkthrough.scope,
            sections: walkthrough.sections,
            at: self.server.now(),
        };
        self.server
            .put(caller.group, &Key::Walkthrough(caller.chat), &walkthrough)
            .await?;
        say("The person can read it beside this chat")
    }

    async fn propose_workflow(
        &self,
        caller: &Caller,
        proposed: ProposeWorkflow,
    ) -> Result<ToolOutput, Problem> {
        if proposed.steps.len() > MOST_STEPS {
            return Err(Problem::other("Keep the workflow to 30 steps"));
        }

        let own = self.server.chat(caller.chat);
        if own.as_ref().is_some_and(has_own_folder)
            && proposed.steps.iter().any(|step| step.folder.is_some())
        {
            return Err(Problem::OnlyOwnFolders);
        }

        let steps = proposed.steps.into_iter().map(|step| Step {
            key: step.key,
            title: step.title,
            work: match step.prompt {
                Some(prompt) => Work::Agent {
                    prompt,
                    folder: step.folder,
                    harness: step.harness,
                },
                None => Work::Approval,
            },
            after: step.after,
            state: StepState::Waiting,
        });
        let workflow = Workflow {
            title: not_empty(proposed.title)?,
            proposed_by: caller.chat,
            state: WorkflowState::Proposed,
            steps: steps.collect(),
            at: self.server.now(),
        };
        if let Some(problem) = workflow.problem() {
            return Err(Problem::other(problem));
        }

        let id = WorkflowId::generate();
        self.server
            .put(caller.group, &Key::Workflow(id), &workflow)
            .await?;
        say(format!(
            "Proposed with the ID {id}. It starts when the person says so. You get a message when \
             it ends"
        ))
    }

    async fn read_workflow(&self, caller: &Caller, named: Named) -> Result<ToolOutput, Problem> {
        let id: WorkflowId = named.id.parse().map_err(|_| not_found())?;
        let workflow = self
            .find::<Workflow>(caller.group, &Key::Workflow(id))
            .await?
            .filter(|workflow| workflow.proposed_by == caller.chat)
            .ok_or_else(not_found)?;
        let mut steps = Vec::new();
        for step in &workflow.steps {
            let mut told = json!({ "key": step.key, "title": step.title, "state": step.state });
            if let StepState::Done {
                chat: Some(chat), ..
            } = step.state
            {
                let answer = self.last_answer(chat).await?;
                told["result"] = json!(answer);
            }

            steps.push(told);
        }

        say_json(&json!({ "title": workflow.title, "state": workflow.state, "steps": steps }))
    }

    fn list_workspaces(&self, caller: &Caller) -> Result<ToolOutput, Problem> {
        let state = self.server.state();
        let mut chats: Vec<&ChatSummary> = state
            .chats
            .values()
            .filter(|chat| chat.group == caller.group && !chat.archived)
            .collect();
        chats.sort_by_key(|chat| std::cmp::Reverse(chat.last_active));
        let listed = chats.into_iter().take(100).map(|chat| {
            let workspace: Option<Workspace> =
                state.records.get(caller.group, &Key::Workspace(chat.chat));
            let name = workspace.and_then(|workspace| workspace.name);
            json!({
                "id": chat.chat,
                "name": name.or_else(|| chat.title.clone()),
                "folder": folder_of(chat),
                "machine": chat.machine,
                "status": chat.status,
                "is_assistant": chat.tags.contains(&Tag::new(ASSISTANT_TAG)),
                "is_this_chat": chat.chat == caller.chat,
            })
        });
        say_json(&listed.collect::<Vec<_>>())
    }

    /// A workspace of the caller's group, or of a group that lets the caller's
    /// group read it.
    async fn readable_chat(&self, caller: &Caller, id: &str) -> Result<ChatSummary, Problem> {
        let id: ChatId = id.parse().map_err(|_| not_found())?;
        let chat = self.server.chat(id).ok_or_else(not_found)?;
        if chat.group == caller.group || self.may_read(caller.group, chat.group).await? {
            return Ok(chat);
        }

        Err(not_found())
    }

    async fn may_read(
        &self,
        reader: Option<GroupId>,
        group: Option<GroupId>,
    ) -> Result<bool, Problem> {
        let command = Command::ReadSettings;
        let reply = self.server.command(command).await?;
        let Reply::Settings(settings) = reply else {
            return Ok(false);
        };
        let mut settings = settings.iter();
        let group = settings.find(|(id, _)| *id == SettingId::Group(group));
        let group = group.and_then(|(_, group)| group.read::<Group>().ok());
        Ok(group.is_some_and(|group| group.readers.contains(&reader)))
    }

    async fn read_workspace(&self, caller: &Caller, named: Named) -> Result<ToolOutput, Problem> {
        let chat = self.readable_chat(caller, &named.id).await?;
        let todos: Option<Vec<Todo>> = self.find(chat.group, &Key::Todos(chat.chat)).await?;
        let answer = self.last_answer(chat.chat).await?;
        say_json(&json!({
            "title": chat.title,
            "status": chat.status,
            "todos": todos.unwrap_or_default(),
            "last_answer": answer,
        }))
    }

    async fn start_workspace(&self, caller: &Caller, start: Start) -> Result<ToolOutput, Problem> {
        let message = not_empty(start.message)?;
        let own = self.server.learn_chat(caller.chat).await;
        let (folder, machine) = match (start.folder, own) {
            (Some(_), Some(own)) if starts_only_own_folders(&own) => {
                return Err(Problem::OnlyOwnFolders);
            }
            (None, Some(own)) if has_own_folder(&own) => (None, own.machine),
            (Some(folder), _) => {
                let near = self.workspace_with(caller.group, &folder);
                let near = near.ok_or_else(|| {
                    Problem::other(
                        "No workspace of this group works in this folder. Ask the person to start \
                         the first one there",
                    )
                })?;
                (Some(folder), near.machine)
            }
            (None, Some(own)) => {
                let folder = folder_of(&own).ok_or(Problem::NoFolder)?;
                (Some(folder.to_string_lossy().into_owned()), own.machine)
            }
            (None, None) => {
                return Err(Problem::other(
                    "This chat is not a workspace. Give the folder of a workspace in your group",
                ));
            }
        };
        let chat = ChatId::generate();
        let start = StartWorkspace {
            chat,
            group: caller.group,
            by: caller.chat,
            folder,
            name: start.name,
            message: format!(
                "Mycelium Workspaces: the agent of the chat \"{}\" started you.\n\n{message}",
                caller.agent
            ),
        };
        let here = self.server.state().machine.clone();
        match machine.filter(|machine| Some(machine) != here.as_ref()) {
            Some(machine) => {
                let request = Request::StartWorkspace(start);
                self.server.ask_machine(machine, request, None).await?;
            }
            None => self.server.start_workspace(start).await?,
        }

        say(format!("{STARTED}{chat}"))
    }

    /// A workspace whose folder is this one or around it.
    fn workspace_with(&self, group: Option<GroupId>, folder: &str) -> Option<ChatSummary> {
        let folder = Path::new(folder);
        let state = self.server.state();
        let mut chats = state.chats.values();
        let near = chats.find(|chat| {
            let around = folder_of(chat);
            chat.group == group
                && !has_own_folder(chat)
                && around.is_some_and(|around| folder.starts_with(around))
        });
        near.cloned()
    }

    async fn send_to_workspace(
        &self,
        caller: &Caller,
        send: SendMessage,
    ) -> Result<ToolOutput, Problem> {
        let message = not_empty(send.message)?;
        let id: ChatId = send.id.parse().map_err(|_| not_found())?;
        let chat = self.server.chat(id);
        let chat = chat.filter(|chat| chat.group == caller.group);
        let chat = chat.ok_or_else(not_found)?;
        if chat.chat == caller.chat {
            return Err(Problem::other("This is your own chat"));
        }

        let own = self.server.chat(caller.chat);
        let answer_to = own.map(|own| format!(", with the ID {}", own.chat));
        let text = format!(
            "Mycelium Workspaces: a message from the agent of the chat \"{}\"{}.\n\n{message}",
            caller.agent,
            answer_to.unwrap_or_default()
        );
        self.server
            .send_text(chat.chat, PromptId::generate(), &text)
            .await?;
        let is_idle = chat.status == Status::Idle;
        say(if is_idle {
            "Sent"
        } else {
            "Sent. Its agent reads it when its turn ends"
        })
    }

    fn list_schedules(&self, caller: &Caller) -> Result<ToolOutput, Problem> {
        let assistant = self.assistant(caller)?;
        let state = self.server.state();
        let schedules = state.records.iter().filter_map(|((group, key), value)| {
            let Key::Schedule(of, id) = key else {
                return None;
            };
            let is_own = *group == caller.group && *of == assistant;
            let schedule: Schedule = value.read().ok().filter(|_| is_own)?;
            let (hour, minute) = (schedule.minute / 60, schedule.minute % 60);
            Some(json!({
                "id": id.to_string(),
                "name": schedule.name,
                "message": schedule.message,
                "repeats": schedule.repeats,
                "time": format!("{hour:02}:{minute:02} UTC"),
                "is_paused": schedule.is_paused,
            }))
        });
        say_json(&schedules.collect::<Vec<_>>())
    }

    async fn add_schedule(&self, caller: &Caller, add: AddSchedule) -> Result<ToolOutput, Problem> {
        let assistant = self.assistant(caller)?;
        let is_real = match add.repeats {
            Repeats::Weekly(day) => day <= 6,
            Repeats::Monthly(day) => (1..=31).contains(&day),
            _ => true,
        };
        if !is_real {
            return Err(Problem::other(
                "Use 0 to 6 for a day of the week, and 1 to 31 for a day of the month",
            ));
        }

        let schedule = Schedule {
            name: not_empty(add.name)?,
            message: not_empty(add.message)?,
            repeats: add.repeats,
            minute: minute_of(&add.time)
                .ok_or_else(|| Problem::other("Write the time in UTC like 09:00"))?,
            since: self.server.now(),
            is_paused: false,
        };
        let id = ScheduleId::generate();
        self.server
            .put(caller.group, &Key::Schedule(assistant, id), &schedule)
            .await?;
        say(format!("Added with the ID {id}"))
    }

    async fn remove_schedule(&self, caller: &Caller, named: Named) -> Result<ToolOutput, Problem> {
        let assistant = self.assistant(caller)?;
        let id: ScheduleId = named.id.parse().map_err(|_| not_found())?;
        let key = Key::Schedule(assistant, id);
        if self.find::<Schedule>(caller.group, &key).await?.is_none() {
            return Err(not_found());
        }

        self.server.remove(caller.group, &[key]).await?;
        say("Removed")
    }

    fn assistant(&self, caller: &Caller) -> Result<AssistantId, Problem> {
        let assistant = self.server.assistant_of(caller.group, caller.chat);
        assistant.ok_or_else(|| Problem::other("Only an assistant can do this"))
    }

    async fn find<T: DeserializeOwned>(
        &self,
        group: Option<GroupId>,
        key: &Key,
    ) -> Result<Option<T>, Problem> {
        match self.server.read_record(group, key).await {
            Ok(record) => Ok(Some(record)),
            Err(Problem::Gone) => Ok(None),
            Err(problem) => Err(problem),
        }
    }

    async fn last_answer(&self, chat: ChatId) -> Result<String, Problem> {
        self.server
            .read_talk(chat, |talk| shorten(talk.answer(), LONGEST_ANSWER))
            .await
    }
}

fn read<T: DeserializeOwned>(arguments: &RawJson) -> Result<T, Problem> {
    arguments
        .read()
        .map_err(|error| Problem::other(format!("The arguments are not right: {error}")))
}

fn say(text: impl Into<String>) -> Result<ToolOutput, Problem> {
    Ok(ToolOutput {
        text: text.into(),
        image: None,
        note: None,
    })
}

fn say_json(value: &impl serde::Serialize) -> Result<ToolOutput, Problem> {
    let text = serde_json::to_string_pretty(value);
    say(text.map_err(|error| Problem::other(error.to_string()))?)
}

fn not_empty(text: String) -> Result<String, Problem> {
    if text.trim().is_empty() {
        return Err(Problem::other("Write some text"));
    }

    Ok(text)
}

fn not_found() -> Problem {
    Problem::other("There is nothing with this ID in your group")
}

fn minute_of(time: &str) -> Option<u16> {
    let (hour, minute) = time.trim_end_matches(" UTC").split_once(':')?;
    let (hour, minute): (u16, u16) = (hour.parse().ok()?, minute.parse().ok()?);
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}
