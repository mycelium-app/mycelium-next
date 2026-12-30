//! What an agent asks for: to start a workflow, to approve a step of one, for a
//! secret, and for an artefact.

use std::{cell::RefCell, collections::HashMap};

use artefacts_client::{AccessRequest, Level, Reader};
use gpui_kit::{
    base::ObservedElement,
    component::{
        StyledExt,
        input::{InputEvent, InputState},
        menu::PopupMenuItem,
    },
    *,
};
use runtime_protocol::{
    id::{ChatId, GroupId, HarnessId},
    variables::is_refused_for,
};
use ui_appearance::{
    TextBox, filled_button, main_button, palette, problem, quiet_button, split_button, text,
};
use workspaces_protocol::{
    message::{SecretValue, What},
    record::{AssistantId, Secret, Work, Workflow, WorkflowId, WorkflowState},
};

use crate::{
    icons::{self, icon},
    records::Records,
    servers::Servers,
    shelf::Shelf,
    widgets::folder_name,
};

pub struct Cards {
    servers: Entity<Servers>,
    /// Kept with what the person typed for as long as the secret is wanted.
    secrets: RefCell<HashMap<(AssistantId, String), Entity<SecretCard>>>,
}

impl Cards {
    pub fn new(servers: Entity<Servers>) -> Self {
        Self {
            servers,
            secrets: RefCell::default(),
        }
    }

    /// What waits for the person in this chat. The steps to approve can be left out,
    /// for a place that shows them already.
    pub fn show(
        &self,
        chat: ChatId,
        group: Option<GroupId>,
        has_approvals: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let records = self.servers.read(cx).records();
        let workflows = records.workflows(chat).filter_map(|(id, workflow)| {
            if workflow.state == WorkflowState::Proposed {
                return Some(self.proposal(id, group, workflow, cx));
            }

            workflow.asks().filter(|_| has_approvals)?;
            Some(self.approval(id, group, workflow, cx))
        });
        let workflows: Vec<AnyElement> = workflows.collect();
        let assistant = records.assistant_of(chat);
        let found = assistant.and_then(|id| Some((id, records.assistant(id)?.1.name.clone())));
        let Some((assistant, name)) = found else {
            return workflows;
        };
        let wanted = records
            .secrets(assistant)
            .filter_map(|(secret, state)| match state {
                Secret::Wanted { reason, .. } => Some((secret.to_owned(), reason.clone())),
                Secret::Saved { .. } => None,
            });
        let wanted: Vec<(String, String)> = wanted.collect();

        let mut cards = self.secrets.borrow_mut();
        cards.retain(|(of, secret), _| {
            *of != assistant || wanted.iter().any(|(name, _)| name == secret)
        });
        let secrets = wanted.into_iter().map(|(secret, reason)| {
            let key = (assistant, secret.clone());
            let card = cards.entry(key).or_insert_with(|| {
                let servers = self.servers.clone();
                cx.new(|cx| {
                    SecretCard::new(
                        servers,
                        group,
                        assistant,
                        secret,
                        reason,
                        name.clone(),
                        window,
                        cx,
                    )
                })
            });
            card.clone().into_any_element()
        });
        let secrets: Vec<AnyElement> = secrets.collect();
        workflows.into_iter().chain(secrets).collect()
    }

    fn proposal(
        &self,
        id: WorkflowId,
        group: Option<GroupId>,
        workflow: &Workflow,
        cx: &App,
    ) -> AnyElement {
        let steps = workflow.steps.iter().zip(workflow.levels());
        let steps = steps.enumerate().map(|(index, (step, level))| {
            let number = level + 1;
            let (title, folder) = match &step.work {
                Work::Approval => ("You approve".to_owned(), None),
                Work::Agent { folder, .. } => (step.title.clone(), folder.as_deref()),
            };
            let folder = folder.map(folder_name).map(str::to_owned);
            let label = match &folder {
                Some(folder) => format!("{number}. {title}, {folder}"),
                None => format!("{number}. {title}"),
            };
            div()
                .id(index)
                .test_support()
                .role(Role::ListItem)
                .aria_label(SharedString::from(label))
                .h_flex()
                .flex_wrap()
                .gap_x(px(4.))
                .child(match &folder {
                    Some(_) => format!("{number}. {title},"),
                    None => format!("{number}. {title}"),
                })
                .children(folder.map(|folder| div().text_color(palette(cx).muted).child(folder)))
        });
        let steps = div()
            .id("steps")
            .role(Role::List)
            .aria_label("Steps")
            .v_flex()
            .gap(px(9.))
            .text_color(palette(cx).soft)
            .children(steps);
        let start = main_button("start-workflow", "Start", cx)
            .on_click(self.change(group, What::StartWorkflow { workflow: id }));
        let decline = quiet_button("decline-workflow", "Decline", cx)
            .on_click(self.change(group, What::DeclineWorkflow { workflow: id }));
        card(
            ElementId::Name(format!("workflow-{id}").into()),
            icons::STEPS,
            "Start this workflow?".into(),
            cx,
        )
        .child(steps)
        .child(buttons().child(start).child(decline))
        .into_any_element()
    }

    fn approval(
        &self,
        id: WorkflowId,
        group: Option<GroupId>,
        workflow: &Workflow,
        cx: &App,
    ) -> AnyElement {
        let title = workflow.asks().map(|step| step.title.clone());
        let [decline, approve] = approve_buttons(id, group, workflow, &self.servers, cx);
        card(
            ElementId::Name(format!("approval-{id}").into()),
            icons::STEPS,
            title.unwrap_or_default().into(),
            cx,
        )
        .child(
            div()
                .text_color(palette(cx).soft)
                .child(workflow.title.clone()),
        )
        .child(buttons().child(approve).child(decline))
        .into_any_element()
    }

    fn change(
        &self,
        group: Option<GroupId>,
        what: What,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static + use<> {
        change(&self.servers, group, what)
    }
}

/// The saved secrets that keep this agent from starting, because of their names.
pub fn refused_secrets(
    assistant: AssistantId,
    agent: &HarnessId,
    records: &Records,
    cx: &App,
) -> Vec<AnyElement> {
    let secrets = records.secrets(assistant).filter(|(name, secret)| {
        matches!(secret, Secret::Saved { .. }) && is_refused_for(agent, name)
    });
    let cards = secrets.map(|(name, _)| {
        let what = "Mycelium Runtime does not let an app give this agent a variable of that name. \
                    Remove the secret under Secrets, and save its value under another name.";
        card(
            ElementId::Name(format!("refused-{name}").into()),
            icons::KEY,
            format!("The agent cannot start with the secret {name}").into(),
            cx,
        )
        .child(div().text_color(palette(cx).soft).child(what))
        .into_any_element()
    });
    cards.collect()
}

/// What an agent asked Artefacts for.
pub fn access_card(request: &AccessRequest, shelf: &Entity<Shelf>, cx: &App) -> AnyElement {
    let (id, name) = (request.id, &request.reader_name);
    let decide = |allowed: Option<Level>| {
        let shelf = shelf.clone();
        move |_: &mut Window, cx: &mut App| {
            shelf.update(cx, |shelf, cx| shelf.decide(id, allowed, cx));
        }
    };
    let what = match request.level {
        Level::View => "open",
        Level::Suggest => "suggest changes to",
        Level::Edit => "edit",
    };
    let title = format!("Let {name} {what} {}?", request.target.title);
    let is_group = matches!(request.reader, Reader::Group(_));
    let consequence = is_group.then(|| format!("Every chat in {name} gets the same access."));
    let others = [Level::View, Level::Suggest, Level::Edit];
    let others = others.into_iter().filter(|level| *level != request.level);
    let others: Vec<_> = others
        .map(|level| (allow_label(name, level), decide(Some(level))))
        .collect();
    let allowed = decide(Some(request.level));
    let allow = main_button("allow-access", allow_label(name, request.level), cx)
        .on_click(move |_, window, cx| allowed(window, cx));
    let more = {
        let colours = *palette(cx);
        filled_button(
            "other-access",
            colours.accent,
            colours.accent_hover,
            colours.on_accent,
            cx,
        )
    };
    let allow = split_button(
        allow,
        more,
        "Other access",
        move |menu, _, _| {
            others.iter().fold(menu, |menu, (label, decide)| {
                let decide = decide.clone();
                menu.item(
                    PopupMenuItem::new(label.clone())
                        .on_click(move |_, window, cx| decide(window, cx)),
                )
            })
        },
        cx,
    );
    let denied = decide(None);
    let deny =
        quiet_button("deny-access", "Deny", cx).on_click(move |_, window, cx| denied(window, cx));
    card(
        ElementId::Name(format!("access-{id}").into()),
        icons::ARTEFACTS,
        title.into(),
        cx,
    )
    .children(consequence)
    .children((!request.reason.is_empty()).then(|| {
        div()
            .text_color(palette(cx).soft)
            .child(request.reason.clone())
    }))
    .child(buttons().flex_wrap().child(allow).child(deny))
    .into_any_element()
}

fn allow_label(name: &str, level: Level) -> SharedString {
    let what = match level {
        Level::View => "view",
        Level::Suggest => "suggest changes",
        Level::Edit => "edit",
    };
    format!("Let {name} {what}").into()
}

/// Decline, and approve the step that the workflow waits with.
pub fn approve_buttons(
    id: WorkflowId,
    group: Option<GroupId>,
    workflow: &Workflow,
    servers: &Entity<Servers>,
    cx: &App,
) -> [AnyElement; 2] {
    let step = workflow.asks().map(|step| step.key.clone());
    let approve = What::ApproveStep {
        workflow: id,
        step: step.unwrap_or_default(),
    };
    let decline = What::DeclineWorkflow { workflow: id };
    [
        quiet_button("decline-step", "Decline", cx)
            .on_click(change(servers, group, decline))
            .into_any_element(),
        main_button("approve-step", "Approve", cx)
            .on_click(change(servers, group, approve))
            .into_any_element(),
    ]
}

fn change(
    servers: &Entity<Servers>,
    group: Option<GroupId>,
    what: What,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static + use<> {
    let servers = servers.clone();
    move |_, _, cx| {
        let what = what.clone();
        servers.update(cx, |servers, cx| servers.change(group, what, cx));
    }
}

fn card(
    id: ElementId,
    picture: &[u8],
    title: SharedString,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .role(Role::Group)
        .aria_label(title.clone())
        .v_flex()
        .w_full()
        .gap(px(11.))
        .px(px(14.))
        .py(px(13.))
        .rounded(px(12.))
        .bg(palette(cx).raised)
        .text_size(text(px(14.), cx))
        .child(
            div()
                .h_flex()
                .gap(px(9.))
                .child(icon(picture).size(px(17.)).flex_none())
                .child(div().min_w_0().font_semibold().child(title)),
        )
}

fn buttons() -> Div {
    div().h_flex().justify_end().gap_2()
}

/// Takes the value of a secret that an assistant asked for.
struct SecretCard {
    servers: Entity<Servers>,
    group: Option<GroupId>,
    assistant: AssistantId,
    secret: String,
    reason: String,
    title: SharedString,
    value: Entity<InputState>,
    problem: Option<SharedString>,
}

impl SecretCard {
    #[allow(
        clippy::too_many_arguments,
        reason = "each is a field of the card, and there is one caller"
    )]
    fn new(
        servers: Entity<Servers>,
        group: Option<GroupId>,
        assistant: AssistantId,
        secret: String,
        reason: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Paste the value")
        });
        cx.subscribe(&value, |this, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => this.save(cx),
            InputEvent::Change => {
                this.problem = None;
                cx.notify();
            }
            _ => {}
        })
        .detach();
        Self {
            servers,
            group,
            assistant,
            title: format!("{name} needs {secret}").into(),
            secret,
            reason,
            value,
            problem: None,
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let value = self.value.read(cx).value().trim().to_owned();
        if value.is_empty() {
            self.problem = Some(format!("Enter the value of {}", self.secret).into());
            cx.notify();
            return;
        }

        let what = What::SaveSecret {
            assistant: self.assistant,
            name: self.secret.clone(),
            value: SecretValue(value),
        };
        let group = self.group;
        self.servers
            .update(cx, |servers, cx| servers.change(group, what, cx));
    }
}

impl Render for SecretCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let decline = What::RemoveSecret {
            assistant: self.assistant,
            name: self.secret.clone(),
        };
        let save = main_button("save-secret", "Save", cx)
            .on_click(cx.listener(|this, _, _, cx| this.save(cx)));
        let decline = quiet_button("decline-secret", "Decline", cx).on_click(change(
            &self.servers,
            self.group,
            decline,
        ));
        card(
            ElementId::Name(format!("wanted-{}", self.secret).into()),
            icons::KEY,
            self.title.clone(),
            cx,
        )
        .child(div().child(self.reason.clone()))
        .child(TextBox::new(self.secret.clone(), &self.value))
        .children(
            self.problem
                .clone()
                .map(|message| problem("secret", message, cx)),
        )
        .child(buttons().child(save).child(decline))
    }
}
