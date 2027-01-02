//! The page of a talk.

use std::collections::HashMap;

use gpui_kit::{
    component::{
        Size, StyledExt, TitleBar,
        button::{Button, ButtonVariants},
        input::{InputEvent, Textarea, TextareaState},
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{id::ChatId, log::Status};
use swarm_protocol::{
    action::{Action, Say},
    id::{AgentId, MessageId, TalkId},
    talk::{Ended, Message},
};
use ui_appearance::{confirm, icon_button, list_entry, palette, text, typing_edge};
use ui_chat::view::chat_title;

use crate::{
    agent::open_in_chats,
    icons::{self, icon},
    memories::{Memories, saved},
    panel::close_button,
    parts::{HEADER, MENU, agent_entry, picture_of},
    shown::{Page, Shown},
    swarm::Swarm,
    words::{clock, day_name, last_part},
};

pub const PANEL_WIDTH: Pixels = px(300.);
const PICTURE: Pixels = px(28.);

pub struct TalkPage {
    swarm: Entity<Swarm>,
    talk: Option<TalkId>,
    input: Entity<TextareaState>,
    drafts: HashMap<TalkId, SharedString>,
    scroll: ScrollHandle,
    /// Only while what was agreed in the talk was saved there.
    memories: Option<Entity<Memories>>,
}

impl TalkPage {
    pub fn new(swarm: Entity<Swarm>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Join in")
                .auto_grow(1, 8)
                .submit_on_enter(true)
        });
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.send(window, cx);
            }
        })
        .detach();
        cx.observe(&swarm, |this, swarm, cx| {
            if let Some(talk) = this.talk {
                swarm.update(cx, |swarm, cx| swarm.read_linked(talk, false, cx));
            }

            this.follow_memories(cx);

            cx.notify();
        })
        .detach();
        Self {
            swarm,
            talk: None,
            input,
            drafts: HashMap::new(),
            scroll: ScrollHandle::new(),
            memories: None,
        }
    }

    pub fn show(&mut self, talk: TalkId, window: &mut Window, cx: &mut Context<Self>) {
        if self.talk == Some(talk) {
            return;
        }

        if let Some(before) = self.talk {
            let draft = self.input.read(cx).value();
            self.drafts.insert(before, draft);
        }

        self.talk = Some(talk);
        self.swarm
            .update(cx, |swarm, cx| swarm.read_linked(talk, true, cx));
        self.follow_memories(cx);
        let draft = self.drafts.remove(&talk).unwrap_or_default();
        self.input.update(cx, |input, cx| {
            input.set_value(draft, window, cx);
            input.focus(window, cx);
        });
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    fn follow_memories(&mut self, cx: &mut Context<Self>) {
        let swarm = self.swarm.read(cx);
        let talk = self.talk.and_then(|talk| swarm.book().talk(talk));
        let ended = talk.and_then(|talk| talk.ended.as_ref());
        if ended.is_none_or(|ended| ended.memory.is_none()) {
            self.memories = None;
        } else if self.memories.is_none() {
            let chats = swarm.chats().clone();
            let memories = cx.new(|cx| Memories::new(chats, cx));
            cx.observe(&memories, |_, _, cx| cx.notify()).detach();
            self.memories = Some(memories);
        }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let words = self.input.read(cx).value().trim().to_owned();
        let Some(talk) = self.talk.filter(|_| !words.is_empty()) else {
            return;
        };

        let say = Action::Say(Box::new(Say {
            message: MessageId::generate(),
            text: words,
            link: None,
            talk,
            start: None,
        }));
        let may_say = self.swarm.read(cx).check(&say).is_ok();
        self.swarm.update(cx, |swarm, cx| swarm.act(say, cx));
        if may_say {
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.scroll.scroll_to_bottom();
        }

        cx.notify();
    }

    fn message_box(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_typing = self.input.focus_handle(cx).is_focused(window);
        let content = div()
            .v_flex()
            .gap_3()
            .pt(px(13.))
            .pr(px(10.))
            .pb(px(10.))
            .pl_4()
            .rounded(px(14.))
            .bg(palette(cx).raised)
            .child(
                Textarea::new(&self.input)
                    .appearance(false)
                    .mx(-Size::Medium.input_px())
                    .my(-Size::Medium.input_py())
                    .accessibility_id("message")
                    .aria_label("Join in"),
            )
            .child(
                div().h_flex().justify_end().child(
                    Button::new("send")
                        .primary()
                        .size(px(34.))
                        .rounded(px(9.))
                        .icon(icon(icons::SEND))
                        .accessibility_label("Send")
                        .tooltip("Send")
                        .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                ),
            );
        typing_edge(content, is_typing, false, cx)
    }

    fn message(&self, id: MessageId, message: &Message, cx: &App) -> impl IntoElement + use<> {
        let swarm = self.swarm.read(cx);
        let colours = *palette(cx);
        let nobody = match message.from_chat {
            Some(_) => "A chat",
            None => "You",
        };
        let name = message.from.map_or(nobody, |from| {
            swarm.book().name(from).unwrap_or("A deleted agent")
        });
        let name = SharedString::from(name.to_owned());
        let time = match day_name(message.at, swarm.now()).as_str() {
            "Today" => format!("{} UTC", clock(message.at)),
            day => format!("{day}, {} UTC", clock(message.at)),
        };
        let picture = message.from.map_or_else(
            || {
                div()
                    .flex_none()
                    .size(PICTURE)
                    .rounded_full()
                    .bg(colours.selected)
            },
            |from| picture_of(from, PICTURE, swarm, cx),
        );
        let link = message.link.map(|chat| self.link(id, chat, cx));
        div()
            .id(ElementId::Name(format!("message-{id}").into()))
            .test_support()
            .role(Role::Article)
            .aria_label(format!("{name}, {time}: {}", message.text))
            .flex()
            .gap_3()
            .max_w(px(680.))
            .child(picture)
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .h_flex()
                            .h(PICTURE)
                            .gap_2()
                            .child(div().min_w_0().truncate().font_semibold().child(name))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(text(px(12.5), cx))
                                    .text_color(colours.muted)
                                    .child(time),
                            ),
                    )
                    .child(message.text.clone())
                    .children(link.map(|link| div().pt_4().child(link))),
            )
    }

    /// A chat that a message is about.
    fn link(&self, message: MessageId, chat: ChatId, cx: &App) -> impl IntoElement + use<> {
        let swarm = self.swarm.read(cx);
        let colours = *palette(cx);
        let group = self
            .talk
            .and_then(|talk| swarm.book().talks.get(&talk)?.group());
        let summary = swarm.linked_chat(chat, group, cx);
        let name = summary.map_or_else(|| "Conversation".into(), chat_title);
        let path = summary.and_then(|summary| summary.path.as_deref());
        let folder = path.map(|path| last_part(path).to_owned());
        let followed = swarm.chats().read(cx).summary(chat);
        let state = followed.map(|summary| match summary.status {
            Status::Waiting => icon(icons::BELL)
                .size(px(14.))
                .text_color(colours.warning)
                .into_any_element(),
            Status::Starting | Status::Working => Spinner::new().into_any_element(),
            Status::Failed => icon(icons::FAILED)
                .size(px(14.))
                .text_color(colours.bad)
                .into_any_element(),
            Status::Paused => icon(icons::PAUSE)
                .size(px(14.))
                .text_color(colours.muted)
                .into_any_element(),
            Status::Idle => icon(icons::DONE)
                .size(px(14.))
                .text_color(colours.good)
                .into_any_element(),
        });
        list_entry(format!("link-{message}"), format!("Open {name}"), false, cx)
            .gap(px(10.))
            .h(px(44.))
            .px(px(14.))
            .max_w(px(600.))
            .rounded(px(10.))
            .bg(colours.raised)
            .child(icon(icons::PROJECT).size(px(16.)).flex_none())
            .child(div().flex_1().min_w_0().truncate().child(name))
            .children(folder.map(|folder| {
                div()
                    .flex_none()
                    .max_w(relative(0.4))
                    .truncate()
                    .text_size(text(px(13.), cx))
                    .text_color(colours.muted)
                    .child(folder)
            }))
            .children(state)
            .on_click(move |_, window, cx| open_in_chats(chat, window, cx))
    }

    fn ended(&self, ended: &Ended, cx: &App) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let (picture, colour, name) = if ended.agreement.is_some() {
            (icons::DONE, colours.good, "Agreed")
        } else {
            (icons::CLOSE, colours.muted, "Ended")
        };
        let words = ended.agreement.clone();
        let memories = self.memories.as_ref().map(|memories| memories.read(cx));
        let saved = ended.memory.and_then(|memory| {
            let place = memories?.place(memory)?;
            Some(saved(memory, place, self.swarm.read(cx), cx))
        });
        let label = match &words {
            Some(words) => format!("{name}: {words}"),
            None => name.to_owned(),
        };
        div()
            .id("ended")
            .test_support()
            .role(Role::Note)
            .aria_label(label)
            .v_flex()
            .gap(px(11.))
            .ml(px(40.))
            .max_w(px(600.))
            .px(px(14.))
            .py(px(13.))
            .rounded(px(12.))
            .bg(colours.raised)
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .text_color(colour)
                    .text_size(text(px(13.), cx))
                    .font_semibold()
                    .child(icon(picture).size(px(15.)))
                    .child(name),
            )
            .children(words)
            .children(saved)
    }
}

impl Render for TalkPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let book = self.swarm.read(cx).book();
        let messages = self.talk.and_then(|talk| book.messages.get(&talk));
        let mut messages: Vec<_> = messages
            .into_iter()
            .flatten()
            .map(|(id, kept)| (*id, &kept.value))
            .collect();
        messages.sort_by_key(|(id, message)| (message.at, *id));
        let messages: Vec<_> = messages
            .into_iter()
            .map(|(id, message)| self.message(id, message, cx).into_any_element())
            .collect();
        let talk = self.talk.and_then(|talk| book.talk(talk));
        let ended = talk.and_then(|talk| talk.ended.as_ref());
        let ended = ended.map(|ended| self.ended(ended, cx).into_any_element());
        div()
            .v_flex()
            .size_full()
            .child(
                div()
                    .id("messages")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        div()
                            .v_flex()
                            .gap_5()
                            .px_6()
                            .pt_3()
                            .pb_5()
                            .children(messages)
                            .children(ended),
                    ),
            )
            .child(div().px_3().pb_3().child(self.message_box(window, cx)))
    }
}

/// What can be done with a talk.
pub fn talk_menu(
    menu: PopupMenu,
    talk: TalkId,
    swarm: &Entity<Swarm>,
    shown: &Entity<Shown>,
    cx: &App,
) -> PopupMenu {
    let known = swarm.read(cx).book().talk(talk);
    let Some(known) = known else {
        return menu;
    };

    let title = known.title.clone();
    let (ender, deleter, list) = (swarm.clone(), swarm.clone(), shown.clone());
    menu.when(known.ended.is_none(), |menu| {
        menu.item(
            PopupMenuItem::new("End the talk")
                .icon(icon(icons::DONE))
                .on_click(move |_, _, cx| {
                    let end = Action::EndTalk {
                        talk,
                        agreement: None,
                        memory: None,
                    };
                    ender.update(cx, |swarm, cx| swarm.act(end, cx));
                }),
        )
    })
    .item(
        PopupMenuItem::new("Delete")
            .danger()
            .icon(icon(icons::DELETE))
            .on_click(move |_, window, cx| {
                let (swarm, shown) = (deleter.clone(), list.clone());
                confirm(
                    format!("Delete “{title}”?"),
                    "Its messages are deleted from all your machines. This cannot be undone.",
                    "Delete",
                    window,
                    cx,
                    move |_, cx| {
                        let delete = Action::DeleteTalk { talk };
                        swarm.update(cx, |swarm, cx| swarm.act(delete, cx));
                        shown.update(cx, |shown, cx| shown.go(Page::Talks, cx));
                    },
                );
            }),
    )
}

/// The agents that take part, and the way to bring in another one.
pub fn members(
    talk: TalkId,
    swarm: &Entity<Swarm>,
    shown: &Entity<Shown>,
    cx: &App,
) -> Option<impl IntoElement + use<>> {
    let state = swarm.read(cx);
    let known = state.book().talk(talk)?;
    let agents = state.agents(None, cx);
    let (inside, outside): (Vec<_>, Vec<_>) = agents
        .into_iter()
        .partition(|(id, ..)| known.members.contains(id));
    let entries: Vec<_> = inside
        .iter()
        .map(|(id, kept, how)| {
            let (id, shown) = (*id, shown.clone());
            agent_entry("member", id, kept, how, false, state, cx).on_click(move |_, _, cx| {
                shown.update(cx, |shown, cx| shown.go(Page::Agent(id), cx));
            })
        })
        .collect();
    let others: Vec<(AgentId, String)> = outside
        .into_iter()
        .filter(|(id, ..)| {
            let bring_in = Action::BringIn { talk, agent: *id };
            state.check(&bring_in).is_ok()
        })
        .map(|(id, kept, _)| (id, kept.value.name.clone()))
        .collect();
    let inviter = swarm.clone();
    let bring_in = icon_button("bring-in", icons::ADD, "Bring in another agent", cx)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            let menu = menu.max_w(MENU).scrollable(true);
            if others.is_empty() {
                return menu.label("No other agent may join");
            }

            others.iter().fold(menu, |menu, (agent, name)| {
                let (swarm, agent) = (inviter.clone(), *agent);
                menu.item(PopupMenuItem::new(name.clone()).on_click(move |_, _, cx| {
                    let bring_in = Action::BringIn { talk, agent };
                    swarm.update(cx, |swarm, cx| swarm.act(bring_in, cx));
                }))
            })
        });
    let bar = TitleBar::new()
        .h(HEADER)
        .pl_4()
        .pr(px(10.))
        .border_b_0()
        .bg(palette(cx).side)
        .child(
            div()
                .h_flex()
                .w_full()
                .child(
                    div()
                        .flex_1()
                        .text_size(text(px(15.), cx))
                        .font_semibold()
                        .child("Taking part"),
                )
                .child(bring_in)
                .child(close_button(shown, cx)),
        );
    Some(
        div().v_flex().size_full().child(bar).child(
            div()
                .id("members")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_2()
                .children(entries),
        ),
    )
}
