//! Everything that waits for the person: questions of agents, and flagged chats.

use gpui_kit::{
    component::{
        Icon, IconName, StyledExt,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{id::ChatId, log::Status};
use ui_appearance::{palette, row, text, times::distance};
use workspaces_protocol::{message::What, record::Flag};

use crate::{
    icons::{self, icon},
    listing::{self, Entry, Stage},
    widgets::{PAGE_WIDTH, assistant_picture, link, one_line, page, sign, symbol, title},
    window::WorkspacesWindow,
};

/// The folder and the time fit beside the title of a card.
const FITS_DETAILS: Pixels = px(560.);

impl WorkspacesWindow {
    /// The chats that wait for the person, also those of assistants. The one that
    /// waits longest is last.
    pub(crate) fn needed(&self, cx: &App) -> Vec<Entry> {
        let chats = self.chats.read(cx);
        let records = self.servers.read(cx).records();
        let mut needed: Vec<Entry> = chats
            .list()
            .into_iter()
            .flatten()
            .map(|summary| listing::entry(summary, chats, records))
            .filter(|entry| entry.stage == Stage::NeedsInput)
            .collect();
        for entry in &mut needed {
            let assistant = records.assistant_of(entry.chat);
            if let Some((_, assistant)) = assistant.and_then(|id| records.assistant(id)) {
                entry.name.clone_from(&assistant.name);
            }
        }

        needed.sort_by_key(|entry| std::cmp::Reverse(entry.at));
        needed
    }

    /// Reads the chats whose agents ask something, to show what it is.
    pub(crate) fn watch_questions(&self, cx: &mut Context<Self>) {
        let waiting: Vec<ChatId> = {
            let chats = self.chats.read(cx);
            let summaries = chats.list().into_iter().flatten();
            summaries
                .filter(|summary| summary.status == Status::Waiting)
                .map(|summary| summary.chat)
                .filter(|chat| chats.chat(*chat).is_none())
                .collect()
        };
        for chat in waiting {
            self.chats.update(cx, |chats, cx| chats.watch(chat, cx));
        }
    }

    pub(crate) fn needs_you(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let needed = self.needed(cx);
        self.replies
            .retain(|chat, _| needed.iter().any(|entry| entry.chat == *chat));
        let is_empty = needed.is_empty() && self.chats.read(cx).list().is_some();
        let cards: Vec<_> = needed
            .iter()
            .map(|entry| self.needed_card(entry, window, cx))
            .collect();
        let nothing = is_empty.then(|| {
            div()
                .pt_2()
                .text_color(palette(cx).muted)
                .child("Nothing needs you")
        });
        div()
            .v_flex()
            .size_full()
            .child(Self::title_bar(
                div()
                    .w_full()
                    .max_w(PAGE_WIDTH)
                    .mx_auto()
                    .child(title("Needs you", px(20.), cx)),
                cx,
            ))
            .child(
                page("needs-you-page").py(px(10.)).child(
                    div()
                        .v_flex()
                        .w_full()
                        .max_w(PAGE_WIDTH)
                        .mx_auto()
                        .gap_3()
                        .children(cards)
                        .children(nothing),
                ),
            )
            .into_any_element()
    }

    fn needed_card(
        &mut self,
        entry: &Entry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let chat = entry.chat;
        let questions = self
            .view
            .update(cx, |view, cx| view.open_questions(chat, window, cx));
        let cards = self.cards.clone();
        let cards = cards.show(chat, entry.group, true, window, cx);
        let records = self.servers.read(cx).records();
        let flag = records.flag(entry.group, chat).cloned();
        let assistant = records.assistant_of(chat);
        let assistant = assistant.and_then(|id| records.assistant(id));
        let picture = match assistant {
            Some((_, assistant)) => {
                assistant_picture(&assistant.icon, &assistant.colour, px(20.), cx)
                    .into_any_element()
            }
            None => symbol(self.group(entry.group, cx), px(17.), cx).into_any_element(),
        };
        let group = self.group(entry.group, cx);
        let of = match assistant {
            Some(_) => group.map(|(_, group)| group.name.clone()),
            None => entry.folder.clone(),
        };
        let at = flag.as_ref().map_or(entry.at, |flag| flag.at);
        let waits = format!("{} ago", distance(at.0, &(self.now)()));
        let fits = window.viewport_size().width >= FITS_DETAILS;
        let name = one_line(entry.name.clone())
            .text_size(text(px(14.), cx))
            .font_medium()
            .text_color(colours.text);
        let of = of.map(|of| one_line(of).when(fits, |of| of.flex_shrink_0().max_w(relative(0.4))));
        let waits = div().flex_none().child(waits);
        let said = if fits {
            div()
                .h_flex()
                .gap(px(9.))
                .child(name)
                .children(of)
                .child(div().flex_1())
                .child(waits)
        } else {
            let details = div()
                .h_flex()
                .min_w_0()
                .gap(px(9.))
                .children(of)
                .child(waits);
            div().v_flex().child(name).child(details)
        };
        let head = link(
            ElementId::Name(format!("needs-{chat}").into()),
            format!("Open {}", entry.name),
            false,
            cx,
        )
        .gap(px(9.))
        .min_h(row(px(26.), cx))
        .text_size(text(px(13.), cx))
        .text_color(colours.muted)
        .child(picture)
        .child(said.flex_1().min_w_0())
        .on_click(cx.listener(move |this, _, window, cx| this.open(chat, window, cx)));
        let flag = flag.map(|flag| self.flag(entry, &flag, window, cx));
        div()
            .id(ElementId::Name(format!("needed-{chat}").into()))
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(entry.name.clone()))
            .v_flex()
            .gap(px(11.))
            .px_4()
            .py(px(14.))
            .rounded(px(12.))
            .bg(colours.raised)
            .child(head)
            .children(questions)
            .children(cards)
            .children(flag)
            .into_any_element()
    }

    fn flag(
        &mut self,
        entry: &Entry,
        flag: &Flag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let colours = *palette(cx);
        let chat = entry.chat;
        let group = entry.group;
        let reply = self.reply(entry, window, cx);
        let send = Button::new(ElementId::Name(format!("reply-{chat}").into()))
            .primary()
            .size(px(32.))
            .icon(Icon::new(IconName::ArrowUp).size_4())
            .accessibility_label("Send reply")
            .tooltip("Send reply")
            .on_click(cx.listener(move |this, _, window, cx| {
                this.send_reply(chat, window, cx);
            }));
        let dismiss = Button::new(ElementId::Name(format!("dismiss-{chat}").into()))
            .ghost()
            .size(px(28.))
            .icon(icon(icons::CLOSE).size_4())
            .accessibility_label("Remove the flag")
            .tooltip("Remove the flag")
            .on_click(cx.listener(move |this, _, _, cx| {
                this.change(group, What::DismissFlag { chat }, cx);
            }));
        div()
            .v_flex()
            .gap(px(11.))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(9.))
                    .child(
                        sign("flag", icons::FLAG, px(16.), colours.warning, "Flagged").mt(px(2.)),
                    )
                    .child(div().flex_1().min_w_0().child(flag.message.clone()))
                    .child(dismiss),
            )
            .child(
                div()
                    .h_flex()
                    .min_h(row(px(42.), cx))
                    .pl(px(4.))
                    .pr(px(5.))
                    .gap_2()
                    .rounded(px(9.))
                    .bg(colours.background)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&reply).appearance(false).aria_label("Reply")),
                    )
                    .child(send),
            )
    }

    fn reply(
        &mut self,
        entry: &Entry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let chat = entry.chat;
        if let Some(reply) = self.replies.get(&chat) {
            return reply.clone();
        }

        let reply = cx.new(|cx| InputState::new(window, cx).placeholder("Reply"));
        cx.subscribe_in(
            &reply,
            window,
            move |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.send_reply(chat, window, cx);
                }
            },
        )
        .detach();
        self.replies.insert(chat, reply.clone());
        reply
    }

    fn send_reply(&mut self, chat: ChatId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.replies.get(&chat).cloned() else {
            return;
        };
        let text = input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            input.update(cx, |input, cx| input.focus(window, cx));
            return;
        }

        self.replies.remove(&chat);
        self.chats.update(cx, |chats, cx| {
            chats.watch(chat, cx);
            chats.send(chat, text.as_str().into(), cx);
        });
        if let Some(entry) = self.entry(chat, cx) {
            self.change(entry.group, What::DismissFlag { chat }, cx);
        }
    }
}
