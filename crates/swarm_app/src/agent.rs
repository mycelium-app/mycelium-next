//! The page of an agent: its rounds, and the conversation of one of them.

use gpui_kit::{
    component::{
        Icon, WindowExt,
        menu::{PopupMenu, PopupMenuItem},
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    id::{ChatId, GroupId, PromptId, RouteId},
    log::Status,
};
use swarm_protocol::{
    action::Action,
    agent::Agent,
    history::{Outcome, Round},
    id::{AgentId, WakeUpId},
};
use ui_appearance::{confirm, done_notice, list_entry, palette, quiet_button, text};
use ui_chat::{
    chats::NewPlace,
    menus::{entry as menu_entry, ticked, with_submenu},
    rows,
    view::{ChatView, Host},
};

use crate::{
    icons::{self, icon},
    parts::{agent_entry, heading, open_app},
    shown::{Page, Shown},
    swarm::Swarm,
    words::{clock, day_and_time, day_name},
};

/// What Swarm adds to the view of an agent's chat.
pub struct AgentChat {
    pub swarm: Entity<Swarm>,
    pub shown: Entity<Shown>,
}

impl AgentChat {
    fn agent(&self, chat: ChatId, cx: &App) -> Option<AgentId> {
        self.swarm.read(cx).book().agent_of(chat)
    }
}

impl Host for AgentChat {
    fn new_title(&self) -> SharedString {
        "New agent".into()
    }

    fn placeholder(&self, chat: Option<ChatId>, cx: &App) -> SharedString {
        let agent = chat.and_then(|chat| self.agent(chat, cx));
        let swarm = self.swarm.read(cx);
        let name = agent.and_then(|agent| swarm.book().name(agent));
        name.map_or_else(|| "Message".into(), |name| format!("Message {name}").into())
    }

    fn place(&self, _: Option<GroupId>, _: &App) -> Option<NewPlace> {
        None
    }

    fn choices(
        &self,
        _: Option<GroupId>,
        _: &mut Window,
        _: &mut Context<ChatView>,
    ) -> Vec<AnyElement> {
        Vec::new()
    }

    fn above_message_box(
        &self,
        _: ChatId,
        _: &mut Window,
        _: &mut Context<ChatView>,
    ) -> Vec<AnyElement> {
        Vec::new()
    }

    fn instead_of_messages(
        &self,
        chat: ChatId,
        _: &mut Window,
        cx: &mut Context<ChatView>,
    ) -> Option<AnyElement> {
        let agent = self.agent(chat, cx)?;
        let shows_rounds = self.shown.read(cx).round.is_none();
        shows_rounds.then(|| rounds(agent, &self.swarm, &self.shown, cx).into_any_element())
    }

    fn only_turn(&self, _: ChatId, cx: &App) -> Option<PromptId> {
        self.shown.read(cx).round
    }

    fn takes_messages(&self, chat: ChatId, cx: &App) -> bool {
        let book = self.swarm.read(cx).book();
        let agent = book.agent_of(chat).and_then(|agent| book.agent(agent));
        !agent.is_some_and(Agent::is_archived)
    }

    fn in_front(&self, chat: Option<ChatId>, cx: &App) -> Option<ChatId> {
        match self.shown.read(cx).page {
            Page::Agent(agent) => chat.filter(|chat| self.agent(*chat, cx) == Some(agent)),
            _ => None,
        }
    }
}

/// The agents it started, and its rounds with the latest first.
pub fn rounds(
    agent: AgentId,
    swarm: &Entity<Swarm>,
    shown: &Entity<Shown>,
    cx: &App,
) -> impl IntoElement + use<> {
    let state = swarm.read(cx);
    let started = state.agents(None, cx);
    let started: Vec<_> = started
        .into_iter()
        .filter(|(_, kept, _)| kept.value.started_by == Some(agent))
        .map(|(id, kept, how)| {
            let shown = shown.clone();
            agent_entry("started", id, kept, &how, false, state, cx).on_click(move |_, _, cx| {
                shown.update(cx, |shown, cx| shown.go(Page::Agent(id), cx));
            })
        })
        .collect();
    let has_started = !started.is_empty();
    let current = current_round(agent, state, cx);
    let current = current.map(|prompt| {
        let doing = state
            .book()
            .agent(agent)
            .map(|known| state.state(agent, known, cx));
        let doing = doing.map_or_else(|| "Working".to_owned(), |how| how.text);
        let row = RoundRow {
            agent,
            prompt,
            chat: None,
            picture: Spinner::new().into_any_element(),
            label: format!("Now: {doing}"),
            text: doing,
            is_quiet: false,
            time: "Now".to_owned(),
        };
        round_row(row, shown, cx)
    });
    let now = state.now();
    let own_chat = state.book().agent(agent).map(|known| known.chat);
    let ended = state.book().rounds.get(&agent);
    let mut ended: Vec<_> = ended
        .into_iter()
        .flatten()
        .map(|(prompt, kept)| (*prompt, &kept.value))
        .collect();
    ended.sort_by_key(|(prompt, round)| std::cmp::Reverse((round.started_at, *prompt)));
    let is_empty = ended.is_empty() && current.is_none();
    let mut rows: Vec<AnyElement> = Vec::new();
    let mut day = String::new();
    if let Some(current) = current {
        day = day_name(now, now);
        rows.push(day_heading(&day, cx));
        rows.push(current.into_any_element());
    }

    for (prompt, round) in ended {
        let of = day_name(round.started_at, now);
        if of != day {
            rows.push(day_heading(&of, cx));
            day = of;
        }

        let chat = Some(round.chat).filter(|chat| Some(*chat) != own_chat);
        rows.push(ended_row(agent, prompt, round, chat, shown, cx).into_any_element());
    }

    div()
        .id("rounds")
        .test_support()
        .role(Role::List)
        .aria_label("Rounds")
        .size_full()
        .overflow_y_scroll()
        .pb_4()
        .when(has_started, |this| {
            this.child(heading("Started by this agent", cx).px_6().pt_3().pb_1())
                .child(div().px_4().children(started))
        })
        .children(rows)
        .when(is_empty, |this| {
            this.child(
                div()
                    .px_6()
                    .pt_3()
                    .text_color(palette(cx).muted)
                    .child("No rounds yet"),
            )
        })
}

fn day_heading(day: &str, cx: &App) -> AnyElement {
    heading(format!("{day}, UTC"), cx)
        .px_6()
        .pt_3()
        .pb_1()
        .into_any_element()
}

/// The round that the agent is in, or that a machine is starting.
pub fn current_round(agent: AgentId, swarm: &Swarm, cx: &App) -> Option<PromptId> {
    let known = swarm.book().agent(agent)?;
    let chat = swarm.chats().read(cx).chat(known.chat);
    let running = chat.and_then(|chat| chat.transcript.running()?.prompt());
    let claimed = known.claim.as_ref().map(|claim| claim.prompt);
    let ended = swarm.book().rounds.get(&agent);
    let has_ended = |prompt: &PromptId| ended.is_some_and(|ended| ended.contains_key(prompt));
    running.or(claimed).filter(|prompt| !has_ended(prompt))
}

struct RoundRow {
    agent: AgentId,
    prompt: PromptId,
    /// Where its conversation is, if that is not the agent's chat any more.
    chat: Option<ChatId>,
    picture: AnyElement,
    label: String,
    text: String,
    is_quiet: bool,
    time: String,
}

fn ended_row(
    agent: AgentId,
    prompt: PromptId,
    round: &Round,
    chat: Option<ChatId>,
    shown: &Entity<Shown>,
    cx: &App,
) -> impl IntoElement + use<> {
    let (picture, says) = outcome_picture(round.outcome, cx);
    let time = clock(round.started_at);
    let row = RoundRow {
        agent,
        prompt,
        chat,
        picture: picture.size(px(15.)).into_any_element(),
        label: format!("{says}, {time} UTC: {}", round.summary),
        text: round.summary.clone(),
        is_quiet: round.outcome == Outcome::NothingToDo,
        time,
    };
    round_row(row, shown, cx)
}

/// How a round ended, as a picture and in words.
fn outcome_picture(outcome: Outcome, cx: &App) -> (Icon, &'static str) {
    let colours = *palette(cx);
    match outcome {
        Outcome::Done => (icon(icons::DONE).text_color(colours.good), "Done"),
        Outcome::NothingToDo => (icon(icons::DONE).text_color(colours.muted), "Nothing to do"),
        Outcome::Stopped => (icon(icons::PAUSE).text_color(colours.muted), "Stopped"),
        Outcome::Failed => (icon(icons::FAILED).text_color(colours.bad), "Failed"),
    }
}

fn round_row(row: RoundRow, shown: &Entity<Shown>, cx: &App) -> impl IntoElement + use<> {
    let colours = *palette(cx);
    let shown = shown.clone();
    let RoundRow {
        agent,
        prompt,
        chat,
        ..
    } = row;
    list_entry(format!("round-{prompt}"), row.label, false, cx)
        .rounded_none()
        .items_start()
        .gap(px(10.))
        .px_6()
        .py(px(10.))
        .text_color(if row.is_quiet {
            colours.muted
        } else {
            colours.text
        })
        .child(
            div()
                .flex()
                .flex_none()
                .w(px(18.))
                .pt(px(3.))
                .child(row.picture),
        )
        .child(div().flex_1().min_w_0().child(row.text))
        .child(
            div()
                .flex_none()
                .text_size(text(px(12.5), cx))
                .text_color(colours.muted)
                .child(row.time),
        )
        .on_click(move |_, window, cx| match chat {
            Some(chat) => open_in_chats(chat, window, cx),
            None => shown.update(cx, |shown, cx| shown.open_round(agent, prompt, cx)),
        })
}

/// "Today at 20:00 UTC", or "Now" for the round that the agent is in.
pub fn round_title(agent: AgentId, prompt: PromptId, swarm: &Swarm) -> String {
    let ended = swarm.book().rounds.get(&agent);
    let ended = ended.and_then(|rounds| rounds.get(&prompt));
    ended.map_or_else(
        || "Now".to_owned(),
        |kept| day_and_time(kept.value.started_at, swarm.now()),
    )
}

/// Whether the agent waits for an answer of the person.
pub fn needs_you(agent: AgentId, swarm: &Swarm, cx: &App) -> bool {
    let chat = swarm.book().agent(agent).map(|agent| agent.chat);
    let summary = chat.and_then(|chat| swarm.chats().read(cx).summary(chat));
    summary.is_some_and(|summary| summary.status == Status::Waiting)
}

/// Archives the agent and every agent it started, and offers to put the same back as
/// they were.
fn archive(agent: AgentId, swarm: &Entity<Swarm>, window: &mut Window, cx: &mut App) {
    let agents = swarm.read(cx).book().with_all_it_started(agent);
    let says = match agents.len() {
        1 => "Agent archived".to_owned(),
        count => format!("{count} agents archived"),
    };
    swarm.update(cx, |swarm, cx| swarm.act(Action::Archive { agent }, cx));
    let swarm = swarm.clone();
    let notice = done_notice(says).action(move |_, _, cx| {
        let (swarm, agents) = (swarm.clone(), agents.clone());
        quiet_button("undo", "Undo", cx).on_click(cx.listener(
            move |notification, _, window, cx| {
                let agents = agents.clone();
                swarm.update(cx, |swarm, cx| {
                    swarm.act(Action::UndoArchive { agents }, cx);
                });
                notification.dismiss(window, cx);
            },
        ))
    });
    window.push_notification(notice, cx);
}

/// What can be done with an agent.
pub fn agent_menu(
    menu: PopupMenu,
    agent: AgentId,
    swarm: &Entity<Swarm>,
    shown: &Entity<Shown>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let state = swarm.read(cx);
    let Some(kept) = state.book().agents.get(&agent) else {
        return menu;
    };

    let name = kept.value.name.clone();
    let (deleter, list) = (swarm.clone(), shown.clone());
    let delete = PopupMenuItem::new("Delete")
        .danger()
        .icon(icon(icons::DELETE))
        .on_click(move |_, window, cx| {
            let (swarm, shown) = (deleter.clone(), list.clone());
            confirm(
                format!("Delete “{name}”?"),
                "Its conversations are deleted with it, from all your machines. Agents \
                 that it started stay. This cannot be undone.",
                "Delete",
                window,
                cx,
                move |_, cx| {
                    swarm.update(cx, |swarm, cx| swarm.act(Action::Delete { agent }, cx));
                    shown.update(cx, |shown, cx| shown.go(Page::Map, cx));
                },
            );
        });
    let act = |action: Action| {
        let swarm = swarm.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            swarm.update(cx, |swarm, cx| swarm.act(action.clone(), cx));
        }
    };
    if kept.value.is_archived() {
        let back = PopupMenuItem::new("Restore")
            .icon(icon(rows::RESTORE))
            .on_click(act(Action::Restore { agent }));
        return menu.item(back).item(delete);
    }

    let pause = if kept.value.paused {
        PopupMenuItem::new("Resume")
            .icon(icon(icons::PLAY))
            .on_click(act(Action::Resume { agent }))
    } else {
        PopupMenuItem::new("Pause")
            .icon(icon(icons::PAUSE))
            .on_click(act(Action::Pause { agent }))
    };
    let with_others = match state.book().with_all_it_started(agent).len() {
        0 | 1 => None,
        2 => Some("it and the one it started".to_owned()),
        count => Some(format!("it and the {} it started", count - 1)),
    };
    let stop = format!("Stop {}", with_others.as_deref().unwrap_or("it"));
    let archives = with_others.map_or_else(
        || "Archive".to_owned(),
        |with_others| format!("Archive {with_others}"),
    );
    let (group, duty) = (kept.group(), kept.value.duty.clone());
    let chosen = state.route(agent, cx);
    let routes: Vec<(RouteId, String)> = state
        .network(cx)
        .map(|network| network.routes_of(group))
        .unwrap_or_default()
        .into_iter()
        .map(|(id, route)| (id, route.name.clone()))
        .collect();
    let (mover, archiver) = (swarm.clone(), swarm.clone());
    let menu = menu
        .item(
            PopupMenuItem::new("Run a round now")
                .icon(icon(icons::RUN_NOW))
                .on_click(act(Action::RunNow {
                    agent,
                    id: WakeUpId::generate(),
                })),
        )
        .item(pause);
    let menu = with_submenu(
        menu,
        Some(icon(icons::MOVE_ROUTE)),
        "Move to another route",
        None,
        window,
        cx,
        move |menu, window, _| {
            routes.iter().fold(menu, |menu, (route, name)| {
                let mut duty = duty.clone();
                duty.route = Some(*route);
                let swarm = mover.clone();
                let item = menu_entry(name.clone(), name.clone());
                menu.item(
                    ticked(item, Some(*route) == chosen, window).on_click(move |_, _, cx| {
                        let action = Action::ChangeDuty {
                            agent,
                            duty: Box::new(duty.clone()),
                            group,
                            chat: ChatId::generate(),
                        };
                        swarm.update(cx, |swarm, cx| swarm.act(action, cx));
                    }),
                )
            })
        },
    );
    menu.item(
        PopupMenuItem::new(archives)
            .icon(icon(rows::ARCHIVE))
            .on_click(move |_, window, cx| archive(agent, &archiver, window, cx)),
    )
    .separator()
    .item(
        PopupMenuItem::new(stop)
            .danger()
            .icon(icon(icons::CLOSE))
            .on_click(act(Action::Stop { agent })),
    )
    .item(delete)
}

/// Shows a chat in Mycelium Chats.
pub fn open_in_chats(chat: ChatId, window: &mut Window, cx: &mut App) {
    let arguments = ["--chat", &chat.to_string()];
    open_app(
        "chats_app",
        &arguments,
        "The conversation did not open",
        window,
        cx,
    );
}
