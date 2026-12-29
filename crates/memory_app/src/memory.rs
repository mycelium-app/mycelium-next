//! The open memory: what is known about it, or how it changed.

use gpui_kit::{
    base::ObservedElement,
    component::{
        StyledExt, TitleBar,
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use memory_protocol::{
    memory::{Memory, MemoryId},
    message::Request,
};
use ui_appearance::{palette, text};

use crate::{
    form::MemoryForm,
    icons, inline,
    widgets::{icon_button, list_heading, more, quiet, title},
    window::{MemoriesWindow, PANEL_WIDTH},
    words::{self, Names, Part},
};

const SIDE: Pixels = px(16.);

impl MemoriesWindow {
    pub(crate) fn panel(&self, id: MemoryId, is_wide: bool, cx: &Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let shows_history = self.shows_history;
        let view = cx.entity();
        let menu = more("memory-menu", "this memory").dropdown_menu_with_anchor(
            Anchor::TopRight,
            move |menu, _, _| {
                let view = view.clone();
                let name = if shows_history {
                    "Details"
                } else {
                    "How it changed"
                };
                menu.item(PopupMenuItem::new(name).on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| {
                        this.shows_history = !shows_history;
                        cx.notify();
                    });
                }))
            },
        );
        let bar = TitleBar::new()
            .h(px(54.))
            .pl(SIDE)
            .pr(px(8.))
            .border_b_0()
            .bg(colours.side)
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(title("Memory", px(15.), cx))
                    .child(menu)
                    .child(
                        icon_button("close-panel", icons::CLOSE, "Close side panel").on_click(
                            cx.listener(|this, _, window, cx| this.close_panel(window, cx)),
                        ),
                    ),
            );
        let memory = self.memories.read(cx).memory(id);
        let content = memory.map(|memory| {
            let (shown, code) = inline::split_code(&memory.text);
            let more = if shows_history {
                self.history(memory, cx)
            } else {
                self.details(memory, cx)
            };
            div()
                .v_flex()
                .child(
                    div()
                        .id("memory-text")
                        .test_support()
                        .role(Role::Paragraph)
                        .aria_label(shown.clone())
                        .px(SIDE)
                        .pt(px(4.))
                        .pb(px(12.))
                        .text_size(text(px(15.), cx))
                        .line_height(text(px(23.), cx))
                        .child(inline::show(shown, code, Vec::new(), cx)),
                )
                .child(more)
        });
        div()
            .id("panel")
            .role(Role::Complementary)
            .aria_label("Memory")
            .v_flex()
            .h_full()
            .bg(colours.side)
            .map(|this| match is_wide {
                true => this.flex_1().min_w_0(),
                false => this.w(PANEL_WIDTH).flex_none(),
            })
            .child(bar)
            .child(
                div()
                    .id(ElementId::Name(format!("panel-{id}").into()))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(content),
            )
            .into_any_element()
    }

    fn details(&self, memory: &Memory, cx: &Context<Self>) -> Div {
        let memories = self.memories.read(cx);
        let now = self.now();
        let filed = &memory.filed;
        let text = |text: String| vec![Part::Text(text)];
        let checked = words::checked(memory, &now, memories);
        let details = [
            ("Group", Some(text(memories.place(filed.place).to_owned()))),
            ("Subject", Some(text(words::filed(filed)))),
            ("Learned", Some(words::learned(memory, &now, memories))),
            ("Checked", checked.map(text)),
            ("Used", words::used(memory, &now, memories)),
        ];
        let details = details.into_iter().filter_map(|(name, value)| {
            let value = self.sentence(name, value?, cx);
            Some(
                div()
                    .flex()
                    .items_start()
                    .px(SIDE)
                    .py(px(5.))
                    .child(
                        div()
                            .flex_none()
                            .w(ui_appearance::text(px(80.), cx))
                            .text_size(ui_appearance::text(px(13.), cx))
                            .text_color(palette(cx).muted)
                            .child(name),
                    )
                    .child(value),
            )
        });
        let id = memory.id;
        let edit = quiet("edit", "Edit", cx).on_click(cx.listener(move |this, _, window, cx| {
            MemoryForm::open(this, Some(id), None, window, cx);
        }));
        let forget =
            quiet("forget", "Forget", cx).on_click(cx.listener(move |this, _, window, cx| {
                this.ask(Request::Forget { ids: vec![id] }, cx);
                this.close_panel(window, cx);
            }));
        div().v_flex().children(details).child(
            div()
                .flex()
                .gap_2()
                .px(SIDE)
                .py(px(14.))
                .child(edit)
                .child(forget),
        )
    }

    fn history(&self, memory: &Memory, cx: &Context<Self>) -> Div {
        let memories = self.memories.read(cx);
        let now = self.now();
        let line = |id: String, what: Vec<Part>, at| {
            div()
                .flex()
                .items_start()
                .gap_3()
                .px(SIDE)
                .py(px(5.))
                .child(self.sentence(id, what, cx))
                .child(
                    div()
                        .flex_none()
                        .text_size(text(px(12.5), cx))
                        .text_color(palette(cx).muted)
                        .child(words::short_day(at, &now)),
                )
        };
        let changes = words::history(memory, memories).into_iter().enumerate();
        let changes: Vec<_> = changes
            .map(|(index, (what, at))| line(format!("change-{index}"), what, at))
            .collect();
        let used = memory.used.chats.iter().map(|used| {
            let what = match memories.chat(used.chat) {
                Some(title) => Part::Chat(used.chat, title.to_owned()),
                None => Part::Text("A chat that is gone".to_owned()),
            };
            line(format!("used-{}", used.chat), vec![what], used.at)
        });
        let used: Vec<_> = used.collect();
        let heading = |name| list_heading(name, cx).px(SIDE).pb(px(6.));
        div()
            .v_flex()
            .pb(px(16.))
            .child(heading("Changes (UTC)").pt(px(6.)))
            .children(changes)
            .when(!used.is_empty(), |this| {
                this.child(heading("Used in").pt(px(12.))).children(used)
            })
    }

    /// Breaks between its words, and opens the chats that it names.
    fn sentence(
        &self,
        id: impl Into<SharedString>,
        parts: Vec<Part>,
        cx: &Context<Self>,
    ) -> ObservedElement<Stateful<Div>> {
        let id = id.into();
        let colours = *palette(cx);
        let said = parts.iter().map(|part| match part {
            Part::Text(text) | Part::Chat(_, text) => text.as_str(),
        });
        let said = said.collect::<Vec<_>>().join(" ");
        let pieces = parts.into_iter().flat_map(|part| match part {
            Part::Text(text) => {
                let words = text.split_whitespace();
                let words = words.map(|word| div().max_w_full().child(word.to_owned()));
                words.map(IntoElement::into_any_element).collect::<Vec<_>>()
            }
            Part::Chat(chat, title) => {
                let link = div()
                    .id(ElementId::Name(format!("{id}-{chat}").into()))
                    .test_support()
                    .role(Role::Link)
                    .aria_label(title.clone())
                    .focusable()
                    .tab_index(0)
                    .max_w_full()
                    .cursor_pointer()
                    .text_color(colours.accent)
                    .hover(|style| style.underline())
                    .focus_visible(|style| style.bg(colours.hover).underline())
                    .child(title)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_chat(chat, window, cx);
                    }));
                vec![link.into_any_element()]
            }
        });
        let pieces: Vec<AnyElement> = pieces.collect();
        div()
            .id(ElementId::Name(id))
            .test_support()
            .role(Role::Label)
            .aria_label(said)
            .flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .gap_x(px(4.))
            .children(pieces)
    }
}
