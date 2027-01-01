//! What an assistant has besides its chat and its files: the work it started, its
//! schedules, its secrets and its instructions.

use gpui_kit::{
    base::ObservedElement,
    component::{
        ActiveTheme, Sizable, StyledExt,
        input::{Textarea, TextareaState},
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::id::{ChatId, GroupId};
use ui_appearance::{confirm, palette, typing_edge};
use ui_chat::{
    chats::{Chats, Membership},
    touch,
};
use workspaces_protocol::{
    message::What,
    record::{
        AssistantId, ScheduleId, Secret, Step, StepState, Work, Workflow, WorkflowId, WorkflowState,
    },
};

use crate::{
    cards::approve_buttons,
    controls::{icon_button, list_entry, main_button, quiet_button, row, text},
    git_panel::empty,
    icons::{self, icon},
    limits::shown_time,
    listing::{self, Entry},
    menu::MenuButton,
    reach::Reach,
    schedule::{Done, ScheduleForm, describe},
    secret_form::open_secret,
    widgets::{entry as item, heading, one_line, sign, stage_sign, symbol},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Work,
    Schedules,
    Secrets,
    Instructions,
}

/// The person wants to see this chat.
pub struct OpenChat(pub ChatId);

pub struct AssistantPanel {
    reach: Reach,
    group: Option<GroupId>,
    assistant: AssistantId,
    part: Part,
    /// The schedule that is written or changed now.
    schedule: Option<Entity<ScheduleForm>>,
    instructions: Entity<TextareaState>,
    /// The instructions that the person began to change.
    before: String,
}

impl EventEmitter<OpenChat> for AssistantPanel {}

impl AssistantPanel {
    pub fn new(
        reach: Reach,
        group: Option<GroupId>,
        assistant: AssistantId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let records = reach.servers.read(cx).records();
        let before = records.instructions(group, assistant).to_owned();
        let shown = before.clone();
        let instructions = cx.new(|cx| TextareaState::new(window, cx).default_value(shown));
        cx.observe_in(&reach.servers, window, |this, _, window, cx| {
            this.follow_instructions(window, cx);
            cx.notify();
        })
        .detach();
        cx.observe(&reach.chats, |_, _, cx| cx.notify()).detach();
        Self {
            reach,
            group,
            assistant,
            part: Part::Work,
            schedule: None,
            instructions,
            before,
        }
    }

    pub fn show(&mut self, part: Part, cx: &mut Context<Self>) {
        self.part = part;
        cx.notify();
    }

    fn change(&self, what: What, cx: &mut Context<Self>) {
        let group = self.group;
        self.reach
            .servers
            .update(cx, |servers, cx| servers.change(group, what, cx));
    }

    /// Shows instructions that changed elsewhere, unless the person changes them too.
    fn follow_instructions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let records = self.reach.servers.read(cx).records();
        let now = records.instructions(self.group, self.assistant).to_owned();
        let is_untouched = *self.instructions.read(cx).value() == *self.before;
        if now != self.before && is_untouched {
            self.write_instructions(now, window, cx);
        }
    }

    fn write_instructions(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.before.clone_from(&text);
        self.instructions
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    fn save_instructions(&mut self, cx: &mut Context<Self>) {
        let text = self.instructions.read(cx).value().to_string();
        self.before.clone_from(&text);
        let assistant = self.assistant;
        self.change(What::SaveInstructions { assistant, text }, cx);
    }

    fn cancel_instructions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let records = self.reach.servers.read(cx).records();
        let now = records.instructions(self.group, self.assistant).to_owned();
        self.write_instructions(now, window, cx);
    }

    fn open_schedule(
        &mut self,
        schedule: Option<ScheduleId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let servers = self.reach.servers.clone();
        let (group, assistant) = (self.group, self.assistant);
        let records = servers.read(cx).records();
        let known = schedule.and_then(|id| {
            let mut schedules = records.schedules(assistant);
            let (_, schedule) = schedules.find(|(known, _)| *known == id)?;
            Some((id, schedule.clone()))
        });
        let form = cx.new(|cx| {
            let known = known.as_ref().map(|(id, schedule)| (*id, schedule));
            ScheduleForm::new(servers, group, assistant, known, window, cx)
        });
        cx.subscribe(&form, |this, _, _: &Done, cx| {
            this.schedule = None;
            cx.notify();
        })
        .detach();
        self.schedule = Some(form);
        cx.notify();
    }

    fn schedules(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(form) = &self.schedule {
            return form.clone().into_any_element();
        }

        let colours = *palette(cx);
        let records = self.reach.servers.read(cx).records();
        let mut schedules: Vec<_> = records.schedules(self.assistant).collect();
        schedules.sort_by_key(|(_, schedule)| schedule.name.to_lowercase());
        let schedules: Vec<_> = schedules
            .into_iter()
            .map(|(id, schedule)| (id, schedule.name.clone(), describe(schedule)))
            .collect();
        let rows: Vec<_> = schedules
            .into_iter()
            .map(|(id, name, when)| {
                let key = ElementId::Name(format!("schedule-{id}").into());
                list_entry(key, format!("{name}, {when}"), false, cx)
                    .mx(px(6.))
                    .py(px(9.))
                    .text_size(text(px(13.), cx))
                    .child(
                        div()
                            .v_flex()
                            .min_w_0()
                            .gap(px(2.))
                            .child(one_line(name).text_color(colours.text))
                            .child(div().text_color(colours.muted).child(when)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_schedule(Some(id), window, cx);
                    }))
            })
            .collect();
        let new = quiet_button("new-schedule", "New schedule", cx)
            .icon(icon(icons::ADD).size_4())
            .on_click(cx.listener(|this, _, window, cx| this.open_schedule(None, window, cx)));
        rows_and_button("schedules", rows, new)
    }

    fn secrets(&self, cx: &mut Context<Self>) -> AnyElement {
        let records = self.reach.servers.read(cx).records();
        let secrets = records.secrets(self.assistant);
        let secrets: Vec<(String, Secret)> = secrets
            .map(|(name, secret)| (name.to_owned(), secret.clone()))
            .collect();
        let rows: Vec<_> = secrets
            .into_iter()
            .map(|(name, secret)| self.secret(name, &secret, cx))
            .collect();
        let servers = self.reach.servers.clone();
        let (group, assistant) = (self.group, self.assistant);
        let new = quiet_button("new-secret", "New secret", cx)
            .icon(icon(icons::ADD).size_4())
            .on_click(move |_, window, cx| {
                open_secret(servers.clone(), group, assistant, None, window, cx);
            });
        rows_and_button("secrets", rows, new)
    }

    fn secret(&self, name: String, secret: &Secret, cx: &mut Context<Self>) -> Div {
        let colours = *palette(cx);
        let (state, colour) = match secret {
            Secret::Saved { at } => (
                format!("Saved {}", self.reach.moment(*at, cx)),
                colours.muted,
            ),
            Secret::Wanted { .. } => ("Asked for".to_owned(), colours.warning),
        };
        let this = cx.entity();
        let known = name.clone();
        let more = format!("More for {name}");
        let menu = icon_button(
            ElementId::Name(format!("secret-menu-{name}").into()),
            icons::MORE,
            more.clone(),
            cx,
        );
        let menu = MenuButton::new(menu, more, Anchor::TopRight, move |menu, _| {
            let (panel, name) = (this.clone(), known.clone());
            let replace = item("Replace", icons::EDIT, move |window, cx| {
                let (servers, group, assistant) = {
                    let panel = panel.read(cx);
                    (panel.reach.servers.clone(), panel.group, panel.assistant)
                };
                open_secret(servers, group, assistant, Some(name.clone()), window, cx);
            });
            let (panel, name) = (this.clone(), known.clone());
            let remove = item("Remove", icons::DELETE, move |window, cx| {
                let (panel, secret) = (panel.clone(), name.clone());
                confirm(
                    format!("Remove {name}?"),
                    "The assistant cannot use it any more. This cannot be undone.",
                    "Remove",
                    window,
                    cx,
                    move |_, cx| {
                        let name = secret.clone();
                        panel.update(cx, |panel, cx| {
                            let assistant = panel.assistant;
                            panel.change(What::RemoveSecret { assistant, name }, cx);
                        });
                    },
                );
            });
            menu.choice(replace).choice(remove.danger())
        });
        div()
            .h_flex()
            .flex_none()
            .gap(px(9.))
            .min_h(row(px(46.), cx))
            .px(px(18.))
            .text_size(text(px(13.), cx))
            .text_color(colours.soft)
            .child(icon(icons::KEY).size_4().flex_none())
            .child(
                one_line(name)
                    .flex_1()
                    .font_family(cx.theme().mono_font_family.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(text(px(12.5), cx))
                    .text_color(colour)
                    .child(state),
            )
            .child(menu)
    }

    fn write(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let cancel = quiet_button("cancel-instructions", "Cancel", cx)
            .on_click(cx.listener(|this, _, window, cx| this.cancel_instructions(window, cx)));
        let save = main_button("save-instructions", "Save", cx)
            .on_click(cx.listener(|this, _, _, cx| this.save_instructions(cx)));
        let is_typing = self.instructions.focus_handle(cx).is_focused(window);
        let typed = div()
            .flex_1()
            .min_h_0()
            .rounded(px(9.))
            .bg(palette(cx).raised)
            .text_size(text(px(13.), cx))
            .child(
                Textarea::new(&self.instructions)
                    .appearance(false)
                    .h_full()
                    .aria_label("Instructions"),
            );
        div()
            .v_flex()
            .size_full()
            .gap(px(10.))
            .px(px(12.))
            .pt(px(4.))
            .pb(px(12.))
            .child(if touch::is_on(cx) {
                typed
            } else {
                typing_edge(typed, is_typing, false, cx)
            })
            .child(
                div()
                    .h_flex()
                    .justify_end()
                    .gap_2()
                    .child(cancel)
                    .child(save),
            )
            .into_any_element()
    }

    fn work(&self, cx: &mut Context<Self>) -> AnyElement {
        let records = self.reach.servers.read(cx).records();
        let chat = records.chat_of(self.assistant);
        let mut ended: Vec<(WorkflowId, Workflow)> = Vec::new();
        let mut shown: Vec<(WorkflowId, Workflow)> = Vec::new();
        for (id, workflow) in records.workflows(chat) {
            match workflow.state {
                WorkflowState::Running => shown.push((id, workflow.clone())),
                WorkflowState::Done | WorkflowState::Failed => ended.push((id, workflow.clone())),
                WorkflowState::Proposed | WorkflowState::Declined => {}
            }
        }

        if shown.is_empty() {
            shown.extend(ended.into_iter().max_by_key(|(_, workflow)| workflow.at));
        }

        shown.sort_by_key(|(_, workflow)| std::cmp::Reverse(workflow.at));
        let started: Vec<ChatId> = records.started_by(chat).collect();
        let chats = self.reach.chats.read(cx);
        let started = started.into_iter().filter_map(|chat| chats.summary(chat));
        let mut started: Vec<Entry> = started
            .map(|summary| listing::entry(summary, chats, records))
            .collect();
        started.sort_by_key(|entry| (entry.stage, std::cmp::Reverse(entry.at)));
        if shown.is_empty() && started.is_empty() {
            return empty("No work yet", cx).into_any_element();
        }

        let title = (!shown.is_empty() && !started.is_empty())
            .then(|| heading("Workspaces", cx).px(px(14.)).pt(px(18.)).pb(px(3.)));
        let workflows: Vec<_> = shown
            .iter()
            .map(|(id, workflow)| self.workflow(*id, workflow, cx))
            .collect();
        let rows: Vec<_> = started
            .iter()
            .map(|entry| {
                let chat = entry.chat;
                let open = cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(OpenChat(chat)));
                started_row("work", entry, &self.reach.chats, cx)
                    .px_2()
                    .py(px(6.))
                    .on_click(open)
            })
            .collect();
        div()
            .id("work")
            .v_flex()
            .size_full()
            .overflow_y_scroll()
            .pb_3()
            .children(workflows)
            .children(title)
            .child(div().v_flex().px_2().children(rows))
            .into_any_element()
    }

    fn workflow(&self, id: WorkflowId, workflow: &Workflow, cx: &mut Context<Self>) -> Div {
        let is_done = |step: &&Step| matches!(step.state, StepState::Done { .. });
        let done = workflow.steps.iter().filter(is_done).count();
        let count = format!("{done} of {}", workflow.steps.len());
        let steps: Vec<_> = workflow
            .steps
            .iter()
            .map(|step| self.step(id, workflow, step, cx))
            .collect();
        div()
            .v_flex()
            .flex_none()
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .px(px(14.))
                    .pt(px(6.))
                    .pb(px(3.))
                    .child(
                        heading(workflow.title.clone(), cx)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(text(px(12.), cx))
                            .text_color(palette(cx).muted)
                            .child(count),
                    ),
            )
            .children(steps)
    }

    fn step(
        &self,
        id: WorkflowId,
        workflow: &Workflow,
        step: &Step,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let mark = |picture: &[u8], colour: Hsla, name: &'static str| {
            sign("state", picture, px(16.), colour, name).into_any_element()
        };
        let picture = match &step.state {
            StepState::Waiting => mark(icons::OPEN_STEP, colours.muted, "Not started"),
            StepState::Running { chat: None, .. } => {
                mark(icons::NEEDS_INPUT, colours.warning, "Needs you")
            }
            StepState::Running { .. } => Spinner::new().small().into_any_element(),
            StepState::Done { .. } => mark(icons::CHECK, colours.good, "Done"),
            StepState::Failed { .. } => mark(icons::FAILED, colours.bad, "Failed"),
            StepState::Declined => mark(icons::FAILED, colours.muted, "Declined"),
        };
        let note = self.note(workflow, step, cx);
        let chat = match &step.state {
            StepState::Running { chat, .. }
            | StepState::Done { chat, .. }
            | StepState::Failed { chat, .. } => *chat,
            StepState::Waiting | StepState::Declined => None,
        };
        let chats = self.reach.chats.read(cx);
        let chat = chat.filter(|chat| chats.summary(*chat).is_some());
        let asks = step.is_asking() && workflow.state == WorkflowState::Running;
        let buttons = asks.then(|| {
            let servers = &self.reach.servers;
            let buttons = approve_buttons(id, self.group, workflow, servers, cx);
            div().h_flex().gap_2().pt_2().children(buttons)
        });
        let label = match &note {
            Some(note) => format!("{}, {note}", step.title),
            None => step.title.clone(),
        };
        let content = div()
            .flex()
            .items_start()
            .w_full()
            .min_w_0()
            .gap(px(10.))
            .px(px(14.))
            .py(px(10.))
            .text_size(text(px(13.5), cx))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w(px(22.))
                    .pt(px(2.))
                    .child(picture),
            )
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .text_color(colours.text)
                    .child(step.title.clone())
                    .children(note.map(|note| {
                        div()
                            .text_size(text(px(12.5), cx))
                            .text_color(colours.muted)
                            .child(note)
                    }))
                    .children(buttons),
            );
        let key = ElementId::Name(format!("step-{id}-{}", step.key).into());
        match chat {
            Some(chat) => list_entry(key, label, false, cx)
                .mx(px(6.))
                .child(content)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenChat(chat))))
                .into_any_element(),
            None => div()
                .id(key)
                .test_support()
                .role(Role::Group)
                .aria_label(SharedString::from(label))
                .flex_none()
                .mx(px(6.))
                .child(content)
                .into_any_element(),
        }
    }

    /// Who did the step and how long it took, or what it waits for.
    fn note(&self, workflow: &Workflow, step: &Step, cx: &App) -> Option<String> {
        match &step.state {
            StepState::Done {
                chat: Some(chat),
                took_ms,
            } => {
                let time = shown_time((*took_ms).max(60_000));
                let chats = self.reach.chats.read(cx);
                let asked_for = match &step.work {
                    Work::Agent { harness, .. } => harness.clone(),
                    Work::Approval => None,
                };
                let harness = asked_for.or_else(|| {
                    let records = self.reach.servers.read(cx).records();
                    listing::entry(chats.summary(*chat)?, chats, records).harness
                });
                Some(match harness {
                    Some(harness) => format!("{}, {time}", chats.harness_name(&harness)),
                    None => time,
                })
            }
            StepState::Done { chat: None, .. } => Some("Approved".to_owned()),
            StepState::Failed { reason, .. } => Some(reason.clone()),
            StepState::Declined => Some("Declined".to_owned()),
            StepState::Waiting => {
                let before = workflow.steps.iter().filter(|other| {
                    let is_done = matches!(other.state, StepState::Done { .. });
                    step.after.contains(&other.key) && !is_done
                });
                let before: Vec<&Step> = before.collect();
                let first = before.first()?;
                Some(match first.work {
                    Work::Approval => "After you approve".to_owned(),
                    Work::Agent { .. } => format!("After {}", first.title),
                })
            }
            StepState::Running { .. } => None,
        }
    }
}

/// A workspace that an agent started. The caller sets its height and what a click
/// does.
pub fn started_row(
    place: &str,
    entry: &Entry,
    chats: &Entity<Chats>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let network = match chats.read(cx).network() {
        Membership::In(network) => Some(network),
        Membership::Unknown | Membership::Alone => None,
    };
    let group = network.and_then(|network| Some((entry.group, network.group(entry.group)?)));
    let label = [
        Some(entry.name.clone()),
        entry.folder.clone(),
        Some(entry.stage.name().to_owned()),
    ];
    let label = label.into_iter().flatten().collect::<Vec<_>>().join(", ");
    let is_in_chat = place != "work";
    let folder = entry.folder.clone().map(|folder| {
        let size = if is_in_chat { px(13.) } else { px(12.) };
        one_line(folder)
            .text_size(text(size, cx))
            .text_color(colours.muted)
    });
    let name = one_line(entry.name.clone()).when(!is_in_chat, |this| this.font_medium());
    let id = ElementId::Name(format!("{place}-{}", entry.chat).into());
    list_entry(id, label, false, cx)
        .gap(px(9.))
        .child(symbol(group, px(16.), cx))
        .map(|this| {
            if is_in_chat {
                let folder = folder.map(|folder| folder.flex_none().max_w(relative(0.4)));
                this.child(name.flex_1()).children(folder)
            } else {
                let both = div().v_flex().flex_1().min_w_0();
                this.child(both.child(name).children(folder))
            }
        })
        .children(stage_sign(entry.stage, cx))
}

fn rows_and_button(
    id: &'static str,
    rows: Vec<impl IntoElement>,
    button: impl IntoElement,
) -> AnyElement {
    div()
        .id(id)
        .v_flex()
        .size_full()
        .overflow_y_scroll()
        .children(rows)
        .child(div().flex().px(px(12.)).py_2().child(button))
        .into_any_element()
}

impl Render for AssistantPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.part {
            Part::Work => self.work(cx),
            Part::Schedules => self.schedules(cx),
            Part::Secrets => self.secrets(cx),
            Part::Instructions => self.write(window, cx),
        }
    }
}
