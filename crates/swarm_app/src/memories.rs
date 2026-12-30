//! What an agent knows from Memories, read from the server of that app.

use std::collections::BTreeSet;

use gpui_kit::{component::StyledExt, prelude::FluentBuilder, *};
use memory_protocol::{
    APP,
    memory::{By, Memory, MemoryId, Place},
    message::{Everything, FromWindow, Store, ToWindow},
};
use runtime_protocol::id::{AppId, ChatId, Timestamp};
use swarm_protocol::agent::Agent;
use ui_appearance::{palette, text};
use ui_chat::chats::Chats;

use crate::{
    channel::{Channel, Heard, To},
    parts::{entry, open_app, problem, quiet_button},
    swarm::Swarm,
    words::day_name,
};

pub struct Memories {
    channel: Entity<Channel<ToWindow>>,
    known: Everything,
    /// What a new channel has sent, until that is everything.
    arriving: Option<Everything>,
    store: Option<Store>,
    problem: Option<String>,
}

/// A memory of an agent, with what the agent last did with it.
struct Known<'a> {
    memory: &'a Memory,
    did: &'static str,
    at: Timestamp,
}

impl Memories {
    pub fn new(chats: Entity<Chats>, cx: &mut Context<Self>) -> Self {
        let channel = cx.new(|cx| Channel::new(chats, AppId::new(APP), To::Any, cx));
        cx.subscribe(&channel, |this, _, heard: &Heard<ToWindow>, cx| {
            this.hear(heard.clone(), cx);
        })
        .detach();
        Self {
            channel,
            known: Everything::default(),
            arriving: None,
            store: None,
            problem: None,
        }
    }

    fn hear(&mut self, heard: Heard<ToWindow>, cx: &mut Context<Self>) {
        match heard {
            Heard::Opened => {
                self.problem = None;
                self.arriving = Some(Everything::default());
                self.channel
                    .update(cx, |channel, cx| channel.send(&FromWindow::Open, cx));
            }
            Heard::Unreachable(reason) => self.problem = Some(reason),
            Heard::Said(ToWindow::Update(update)) => {
                let everything = self.arriving.as_mut().unwrap_or(&mut self.known);
                everything.apply(update);
                self.channel
                    .update(cx, |channel, cx| channel.send(&FromWindow::Applied, cx));
            }
            Heard::Said(ToWindow::Store(store)) => {
                self.store = Some(store);
                if let Some(arrived) = self.arriving.take() {
                    self.known = arrived;
                }
            }
            Heard::Said(ToWindow::Answer { .. }) => {}
        }

        cx.notify();
    }

    /// Whom a memory is for, unless it was forgotten.
    pub fn place(&self, id: MemoryId) -> Option<Place> {
        let memory = self.known.memories.get(&id)?;
        memory.forgotten.is_none().then_some(memory.filed.place)
    }

    /// What the agent learned or used, the newest first.
    fn of(&self, agent: &Agent) -> Vec<Known<'_>> {
        let mut chats: BTreeSet<ChatId> = agent.old_chats.iter().copied().collect();
        chats.insert(agent.chat);
        let memories = self.known.memories.values();
        let memories = memories.filter(|memory| memory.forgotten.is_none());
        let mut known: Vec<_> = memories
            .filter_map(|memory| {
                let is_own = matches!(memory.learned.by, By::Agent(chat) if chats.contains(&chat));
                let learned = is_own.then_some(("Learned", memory.learned.at));
                let used = memory.used.chats.iter();
                let used = used.filter(|used| chats.contains(&used.chat));
                let used = used.map(|used| ("Used", used.at));
                let (did, at) = used.chain(learned).max_by_key(|(_, at)| *at)?;
                Some(Known { memory, did, at })
            })
            .collect();
        known.sort_by_key(|known| (known.at, known.memory.id));
        known.reverse();
        known
    }
}

/// The memories of an agent, and the way to all of them.
pub fn list(memories: &Memories, agent: &Agent, now: Timestamp, cx: &App) -> AnyElement {
    let known = memories.of(agent);
    let is_empty = known.is_empty() && memories.store.is_some();
    let rows: Vec<_> = known
        .iter()
        .map(|known| row_of(known, now, cx).into_any_element())
        .collect();
    let reason = memories.problem.clone();
    div()
        .id("memories")
        .size_full()
        .overflow_y_scroll()
        .children(rows)
        .when(is_empty, |this| {
            this.child(
                div()
                    .px_4()
                    .text_size(text(px(13.), cx))
                    .text_color(palette(cx).muted)
                    .child("Nothing learned or used yet"),
            )
        })
        .children(reason.map(|reason| div().px_4().pt_2().child(problem(reason, cx))))
        .child(
            div().flex().px_4().py(px(10.)).child(
                quiet_button("open-memories", "Open Memories", cx)
                    .on_click(|_, window, cx| open_memories(None, window, cx)),
            ),
        )
        .into_any_element()
}

fn row_of(known: &Known<'_>, now: Timestamp, cx: &App) -> impl IntoElement + use<> {
    let id = known.memory.id;
    let words = known.memory.text.clone();
    let detail = match day_name(known.at, now).as_str() {
        day @ ("Today" | "Yesterday") => format!("{} {}", known.did, day.to_lowercase()),
        day => format!("{} on {day}", known.did),
    };
    entry(
        format!("memory-{id}"),
        format!("{words}, {detail}"),
        false,
        cx,
    )
    .px_4()
    .py(px(9.))
    .rounded_none()
    .text_size(text(px(13.), cx))
    .child(
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .line_height(relative(1.54))
            .child(words)
            .child(
                div()
                    .text_size(text(px(12.), cx))
                    .text_color(palette(cx).muted)
                    .child(detail),
            ),
    )
    .on_click(move |_, window, cx| open_memories(Some(id), window, cx))
}

/// Says that what was agreed was saved, and for whom.
pub fn saved(id: MemoryId, place: Place, swarm: &Swarm, cx: &App) -> impl IntoElement + use<> {
    let whom = match place {
        Place::EveryGroup => "every group".to_owned(),
        Place::Group(group) => swarm.group_name(Some(group), cx),
    };
    let words = format!("Saved in Memories, for {whom}");
    let colours = *palette(cx);
    div()
        .id("saved")
        .test_support()
        .role(Role::Link)
        .aria_label(words.clone())
        .focusable()
        .tab_index(0)
        .cursor_pointer()
        .text_size(text(px(13.), cx))
        .text_color(colours.accent)
        .hover(|style| style.underline())
        .focus_visible(|style| style.underline())
        .child(words)
        .on_click(move |_, window, cx| open_memories(Some(id), window, cx))
}

fn open_memories(memory: Option<MemoryId>, window: &mut Window, cx: &mut App) {
    let id = memory.map(|memory| memory.to_string());
    let arguments: Vec<&str> = match &id {
        Some(id) => vec!["--memory", id],
        None => Vec::new(),
    };
    open_app(
        "memory_app",
        &arguments,
        "Memories did not open",
        window,
        cx,
    );
}
