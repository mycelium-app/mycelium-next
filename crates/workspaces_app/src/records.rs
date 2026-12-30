//! What the server keeps, with what the person changed and it has not confirmed.

use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
};

use runtime_protocol::id::{ChatId, GroupId, MachineId, Timestamp};
use workspaces_protocol::{
    message::{Change, What},
    record::{
        Assistant, AssistantId, Flag, Goal, GoalState, Item, Key, Schedule, ScheduleId, Secret,
        StepState, Todo, Walkthrough, Workflow, WorkflowId, WorkflowState, Workspace,
    },
};

pub type Place = (Option<GroupId>, Key);
type Items = BTreeMap<Place, Item>;

#[derive(Default)]
pub struct Records {
    known: Items,
    /// The records that arrive again, until all of them are there.
    incoming: Option<Items>,
    waiting: Vec<Waiting>,
    /// `known`, with every change in `waiting`.
    shown: Items,
    is_loaded: bool,
    last_change: u64,
}

/// A change that the server has not confirmed.
struct Waiting {
    id: u64,
    change: Change,
    at: Timestamp,
    places: BTreeSet<Place>,
    /// The server has already sent what became of it.
    is_overtaken: bool,
    is_slow: bool,
}

impl Records {
    /// Whether every record has arrived once.
    pub fn is_loaded(&self) -> bool {
        self.is_loaded
    }

    /// Every record is about to arrive again.
    pub fn start(&mut self) {
        self.incoming = Some(Items::new());
    }

    /// Every record has arrived. The others are gone.
    pub fn finish(&mut self) {
        if let Some(incoming) = self.incoming.take() {
            self.known = incoming;
            self.is_loaded = true;
            self.refresh();
        }
    }

    pub fn put(&mut self, place: Place, item: Item) {
        self.overtake(&place);
        let items = self.incoming.as_mut().unwrap_or(&mut self.known);
        items.insert(place, item);
        self.refresh();
    }

    pub fn remove(&mut self, place: &Place) {
        self.overtake(place);
        let items = self.incoming.as_mut().unwrap_or(&mut self.known);
        items.remove(place);
        self.refresh();
    }

    /// Shows a change before the server has confirmed it, and returns its number.
    pub fn begin(&mut self, change: Change, at: Timestamp) -> u64 {
        let before = self.shown.clone();
        apply(&mut self.shown, &change, at);
        let all = before.keys().chain(self.shown.keys());
        let places = all
            .filter(|place| before.get(place) != self.shown.get(place))
            .cloned()
            .collect();
        self.last_change += 1;
        self.waiting.push(Waiting {
            id: self.last_change,
            change,
            at,
            places,
            is_overtaken: false,
            is_slow: false,
        });
        self.last_change
    }

    /// The server did it.
    pub fn confirm(&mut self, id: u64) {
        if let Some(waiting) = self.take(id) {
            if !waiting.is_overtaken {
                apply(&mut self.known, &waiting.change, waiting.at);
            }

            self.refresh();
        }
    }

    /// The server refused it. Returns the change, to offer it again.
    pub fn take_back(&mut self, id: u64) -> Option<Change> {
        let waiting = self.take(id)?;
        self.refresh();
        Some(waiting.change)
    }

    /// The person should see that the change still waits.
    pub fn slow_down(&mut self, id: u64) {
        let waiting = self.waiting.iter_mut().find(|waiting| waiting.id == id);
        if let Some(waiting) = waiting {
            waiting.is_slow = true;
        }
    }

    /// Whether a change to this record takes long.
    pub fn is_slow(&self, group: Option<GroupId>, key: &Key) -> bool {
        let place = (group, key.clone());
        let mut waiting = self.waiting.iter();
        waiting.any(|waiting| waiting.is_slow && waiting.places.contains(&place))
    }

    fn take(&mut self, id: u64) -> Option<Waiting> {
        let place = self.waiting.iter().position(|waiting| waiting.id == id)?;
        Some(self.waiting.remove(place))
    }

    fn overtake(&mut self, place: &Place) {
        for waiting in &mut self.waiting {
            waiting.is_overtaken |= waiting.places.contains(place);
        }
    }

    fn refresh(&mut self) {
        self.shown.clone_from(&self.known);
        let waiting = mem::take(&mut self.waiting);
        for change in &waiting {
            apply(&mut self.shown, &change.change, change.at);
        }

        self.waiting = waiting;
    }

    fn get(&self, group: Option<GroupId>, key: Key) -> Option<&Item> {
        self.shown.get(&(group, key))
    }

    pub fn workspace(&self, group: Option<GroupId>, chat: ChatId) -> Option<&Workspace> {
        match self.get(group, Key::Workspace(chat))? {
            Item::Workspace(workspace) => Some(workspace),
            _ => None,
        }
    }

    pub fn todos(&self, group: Option<GroupId>, chat: ChatId) -> &[Todo] {
        match self.get(group, Key::Todos(chat)) {
            Some(Item::Todos(todos)) => todos,
            _ => &[],
        }
    }

    pub fn goal(&self, group: Option<GroupId>, chat: ChatId) -> Option<&Goal> {
        match self.get(group, Key::Goal(chat))? {
            Item::Goal(goal) => Some(goal),
            _ => None,
        }
    }

    pub fn flag(&self, group: Option<GroupId>, chat: ChatId) -> Option<&Flag> {
        match self.get(group, Key::Flag(chat))? {
            Item::Flag(flag) => Some(flag),
            _ => None,
        }
    }

    pub fn walkthrough(&self, group: Option<GroupId>, chat: ChatId) -> Option<&Walkthrough> {
        match self.get(group, Key::Walkthrough(chat))? {
            Item::Walkthrough(walkthrough) => Some(walkthrough),
            _ => None,
        }
    }

    pub fn instructions(&self, group: Option<GroupId>, assistant: AssistantId) -> &str {
        match self.get(group, Key::Instructions(assistant)) {
            Some(Item::Instructions(text)) => text,
            _ => "",
        }
    }

    /// Whether the machine had a sign-in to Artefacts of its own.
    pub fn had_artefacts_sign_in(&self, machine: &MachineId) -> bool {
        self.get(None, Key::Artefacts(machine.clone())).is_some()
    }

    pub fn assistants(&self) -> impl Iterator<Item = (Option<GroupId>, AssistantId, &Assistant)> {
        self.shown
            .iter()
            .filter_map(|((group, key), item)| match (key, item) {
                (Key::Assistant(id), Item::Assistant(assistant)) => Some((*group, *id, assistant)),
                _ => None,
            })
    }

    pub fn assistant(&self, id: AssistantId) -> Option<(Option<GroupId>, &Assistant)> {
        let mut assistants = self.assistants();
        let (group, _, assistant) = assistants.find(|(_, known, _)| *known == id)?;
        Some((group, assistant))
    }

    pub fn assistant_of(&self, chat: ChatId) -> Option<AssistantId> {
        let mut assistants = self.assistants();
        let found = assistants.find(|(_, id, known)| known.chat(*id) == chat);
        found.map(|(_, id, _)| id)
    }

    /// The one chat of an assistant, also before it was started.
    pub fn chat_of(&self, assistant: AssistantId) -> ChatId {
        match self.assistant(assistant) {
            Some((_, known)) => known.chat(assistant),
            None => assistant.first_chat(),
        }
    }

    /// Whether the server has the assistant, with every change to it.
    pub fn is_saved(&self, assistant: AssistantId) -> bool {
        let chat = self.chat_of(assistant);
        let mut known = self.known.keys();
        let mut waiting = self.waiting.iter().flat_map(|waiting| &waiting.places);
        known.any(|(_, key)| *key == Key::Assistant(assistant))
            && !waiting.any(|(_, key)| key.is_of_assistant(assistant, chat))
    }

    /// By name.
    pub fn secrets(&self, assistant: AssistantId) -> impl Iterator<Item = (&str, &Secret)> {
        self.shown
            .iter()
            .filter_map(move |((_, key), item)| match (key, item) {
                (Key::Secret(of, name), Item::Secret(secret)) if *of == assistant => {
                    Some((name.as_str(), secret))
                }
                _ => None,
            })
    }

    /// The folders of projects on a machine, by the names of the projects.
    pub fn project_folders(&self, machine: &MachineId) -> Vec<String> {
        let projects = self.shown.values().filter_map(|item| match item {
            Item::Project(project) => Some((&project.name, project.folders.get(machine)?)),
            _ => None,
        });
        let mut folders: Vec<(&String, &String)> = projects.collect();
        folders.sort();
        folders
            .into_iter()
            .map(|(_, folder)| folder.clone())
            .collect()
    }

    pub fn schedules(
        &self,
        assistant: AssistantId,
    ) -> impl Iterator<Item = (ScheduleId, &Schedule)> {
        self.shown
            .iter()
            .filter_map(move |((_, key), item)| match (key, item) {
                (Key::Schedule(of, id), Item::Schedule(schedule)) if *of == assistant => {
                    Some((*id, schedule))
                }
                _ => None,
            })
    }

    /// The workspaces that a chat's agent started.
    pub fn started_by(&self, by: ChatId) -> impl Iterator<Item = ChatId> {
        self.shown
            .iter()
            .filter_map(move |((_, key), item)| match (key, item) {
                (Key::Workspace(chat), Item::Workspace(workspace))
                    if workspace.started_by == Some(by) =>
                {
                    Some(*chat)
                }
                _ => None,
            })
    }

    /// Whether a workflow or a secret of the chat waits for the person.
    pub fn asks(&self, chat: ChatId) -> bool {
        let is_wanted = |assistant| {
            let mut secrets = self.secrets(assistant);
            secrets.any(|(_, secret)| matches!(secret, Secret::Wanted { .. }))
        };
        let mut workflows = self.workflows(chat);
        workflows.any(|(_, workflow)| {
            workflow.state == WorkflowState::Proposed || workflow.asks().is_some()
        }) || self.assistant_of(chat).is_some_and(is_wanted)
    }

    /// Those that a chat's agent proposed.
    pub fn workflows(&self, chat: ChatId) -> impl Iterator<Item = (WorkflowId, &Workflow)> {
        self.shown
            .iter()
            .filter_map(move |((_, key), item)| match (key, item) {
                (Key::Workflow(id), Item::Workflow(workflow)) if workflow.proposed_by == chat => {
                    Some((*id, workflow))
                }
                _ => None,
            })
    }
}

fn workspace(items: &mut Items, group: Option<GroupId>, chat: ChatId) -> Option<&mut Workspace> {
    let item = items
        .entry((group, Key::Workspace(chat)))
        .or_insert_with(|| Item::Workspace(Workspace::default()));
    match item {
        Item::Workspace(workspace) => Some(workspace),
        _ => None,
    }
}

fn goal(items: &mut Items, group: Option<GroupId>, chat: ChatId) -> Option<&mut Goal> {
    match items.get_mut(&(group, Key::Goal(chat)))? {
        Item::Goal(goal) => Some(goal),
        _ => None,
    }
}

fn workflow(items: &mut Items, group: Option<GroupId>, id: WorkflowId) -> Option<&mut Workflow> {
    match items.get_mut(&(group, Key::Workflow(id)))? {
        Item::Workflow(workflow) => Some(workflow),
        _ => None,
    }
}

/// Does what the server does with a change.
fn apply(items: &mut Items, change: &Change, at: Timestamp) {
    let group = change.group;
    match &change.what {
        What::Rename { chat, name } => {
            let name = name.as_deref().map(str::trim);
            let name = name.filter(|name| !name.is_empty()).map(str::to_owned);
            if let Some(workspace) = workspace(items, group, *chat) {
                workspace.name = name;
            }
        }
        What::Seen { chat, at } => {
            if let Some(workspace) = workspace(items, group, *chat) {
                workspace.seen_at = workspace.seen_at.max(Some(*at));
            }
        }
        What::Forget { chat } => {
            for key in Key::of_chat(*chat) {
                items.remove(&(group, key));
            }
        }
        What::SetGoal { chat, text, limits } => {
            let new = Goal {
                text: text.clone(),
                limits: limits.clone(),
                state: GoalState::Active,
                worked_ms: 0,
                working_since: None,
                prompt: None,
                tokens: None,
                has_unknown_tokens: false,
                has_unknown_short_window: false,
                has_unknown_weekly_window: false,
                turns: 0,
            };
            match goal(items, group, *chat) {
                Some(goal) => {
                    goal.text = new.text;
                    goal.limits = new.limits;
                    goal.state = new.state;
                }
                None => {
                    items.insert((group, Key::Goal(*chat)), Item::Goal(new));
                }
            }
        }
        What::PauseGoal { chat } => {
            if let Some(goal) = goal(items, group, *chat) {
                goal.state = GoalState::Paused;
            }
        }
        What::ResumeGoal { chat } => {
            if let Some(goal) = goal(items, group, *chat) {
                goal.state = GoalState::Active;
            }
        }
        What::RemoveGoal { chat } => {
            items.remove(&(group, Key::Goal(*chat)));
        }
        What::DismissFlag { chat } => {
            items.remove(&(group, Key::Flag(*chat)));
        }
        What::SaveAssistant { assistant, look } => {
            let place = (group, Key::Assistant(*assistant));
            let (created_at, new_chat) = match items.get(&place) {
                Some(Item::Assistant(old)) => (old.created_at, old.new_chat),
                _ => (at, None),
            };
            let saved = Assistant {
                name: look.name.clone(),
                icon: look.icon.clone(),
                colour: look.colour.clone(),
                route: look.route,
                machine: look.machine.clone(),
                created_at,
                new_chat,
            };
            items.insert(place, Item::Assistant(saved));
        }
        What::SaveInstructions { assistant, text } => {
            let place = (group, Key::Instructions(*assistant));
            items.insert(place, Item::Instructions(text.clone()));
        }
        What::DeleteAssistant { assistant } => {
            let chat = match items.get(&(group, Key::Assistant(*assistant))) {
                Some(Item::Assistant(known)) => known.chat(*assistant),
                _ => assistant.first_chat(),
            };
            items.retain(|(_, key), _| !key.is_of_assistant(*assistant, chat));
        }
        What::SaveSchedule {
            assistant,
            schedule,
            to,
        } => {
            let place = (group, Key::Schedule(*assistant, *schedule));
            items.insert(place, Item::Schedule(to.clone()));
        }
        What::DeleteSchedule {
            assistant,
            schedule,
        } => {
            items.remove(&(group, Key::Schedule(*assistant, *schedule)));
        }
        What::SaveSecret {
            assistant, name, ..
        } => {
            let place = (group, Key::Secret(*assistant, name.clone()));
            items.insert(place, Item::Secret(Secret::Saved { at }));
        }
        What::RemoveSecret { assistant, name } => {
            items.remove(&(group, Key::Secret(*assistant, name.clone())));
        }
        What::StartWorkflow { workflow: id } => {
            if let Some(workflow) = workflow(items, group, *id) {
                workflow.state = WorkflowState::Running;
            }
        }
        What::DeclineWorkflow { workflow: id } => {
            if let Some(workflow) = workflow(items, group, *id) {
                workflow.state = WorkflowState::Declined;
            }
        }
        What::ApproveStep { workflow: id, step } => {
            let workflow = workflow(items, group, *id);
            let mut steps = workflow
                .into_iter()
                .flat_map(|workflow| &mut workflow.steps);
            if let Some(step) = steps.find(|known| known.key == *step) {
                step.state = StepState::Done {
                    chat: None,
                    took_ms: 0,
                };
            }
        }
        What::ForgetArtefactsSignIn { machine } => {
            items.remove(&(group, Key::Artefacts(machine.clone())));
        }
    }
}
