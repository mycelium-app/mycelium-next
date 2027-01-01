//! The search in the chats: its field, and what it finds in place of the list.

use std::{ops::Range, time::Duration};

use gpui_kit::{
    component::{
        Sizable, StyledExt,
        button::Button,
        input::{Input, InputState},
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    command::{ChatSummary, Command, Reply},
    id::{ChatId, Mark, Tag},
    search::{Found, Source},
};
use ui_appearance::{
    list_entry, palette, problem, quiet_button, row, small_icon_button, text, typing_edge,
};
use ui_chat::{
    network::Network,
    rows,
    touch::{self, round_button},
    view::{chat_title, symbol},
};

use crate::window::{ChatsWindow, TAG, group_of};

actions!(chats_app, [SearchChats, ClearSearch]);

const LIMIT: u32 = 200;
const SLOW: Duration = Duration::from_millis(500);
const CONTEXT: &str = "SearchResults";

pub(crate) fn bindings() -> [KeyBinding; 2] {
    [
        KeyBinding::new("ctrl-f", SearchChats, None),
        KeyBinding::new("escape", ClearSearch, Some(CONTEXT)),
    ]
}

pub(crate) struct Search {
    pub(crate) input: Entity<InputState>,
    asked: u64,
    answered: u64,
    found: Option<(SharedString, Result<Vec<Found>, SharedString>)>,
    is_slow: bool,
    opened: Option<(ChatId, Mark)>,
}

impl Search {
    pub(crate) fn new(window: &mut Window, cx: &mut App) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search chats")
                .clean_on_escape()
        });
        Self {
            input,
            asked: 0,
            answered: 0,
            found: None,
            is_slow: false,
            opened: None,
        }
    }

    pub(crate) fn has_answer(&self) -> bool {
        self.found.is_some()
    }
}

impl ChatsWindow {
    pub(crate) fn search(&mut self, cx: &mut Context<Self>) {
        self.search.asked += 1;
        self.search.is_slow = false;
        let number = self.search.asked;
        let text = self.search.input.read(cx).value();
        let text = SharedString::from(text.trim().to_owned());
        if text.is_empty() {
            self.search.found = None;
            self.search.opened = None;
            cx.notify();
            return;
        }

        let command = Command::SearchChats {
            text: text.to_string(),
            tags: [Tag::new(TAG)].into(),
            limit: LIMIT,
        };
        let answer = self.chats.read(cx).connection().request(command);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.search.asked != number {
                    return;
                }

                let found = match answer {
                    Ok(Reply::Found(found)) => Ok(found),
                    Ok(_) => return,
                    Err(error) => Err(error.to_string().into()),
                };
                this.search.answered = number;
                this.search.is_slow = false;
                this.search.found = Some((text, found));
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW).await;
            let _ = this.update(cx, |this, cx| {
                if this.search.asked == number && this.search.answered != number {
                    this.search.is_slow = true;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.input.update(cx, |input, cx| {
            input.clean(window, cx);
            input.focus(window, cx);
        });
    }

    pub(crate) fn search_field(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let has_text = !self.search.input.read(cx).value().is_empty();
        let symbol = if self.search.is_slow {
            searching().into_any_element()
        } else {
            rows::icon(rows::SEARCH)
                .size(px(16.))
                .flex_none()
                .text_color(colours.muted)
                .into_any_element()
        };
        let is_typing = self.search.input.focus_handle(cx).is_focused(window);
        let field = div()
            .h_flex()
            .flex_none()
            .h(row(px(34.), cx))
            .mt(px(8.))
            .mb(px(2.))
            .mx(px(8.))
            .pl(px(9.))
            .pr(px(4.))
            .gap(px(8.))
            .bg(colours.raised)
            .rounded(px(8.))
            .child(symbol)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search.input)
                        .appearance(false)
                        .aria_label("Search chats"),
                ),
            )
            .when(has_text, |this| {
                this.child(
                    small_icon_button("clear-search", rows::CLOSE, "Clear search", cx)
                        .on_click(cx.listener(|this, _, window, cx| this.clear_search(window, cx))),
                )
            });
        typing_edge(field, is_typing, false, cx)
    }

    /// The top of the page to search on a phone.
    pub(crate) fn search_header(&self, back: Button, cx: &mut Context<Self>) -> Div {
        let has_text = !self.search.input.read(cx).value().is_empty();
        let slow = self.search.is_slow.then(searching);
        let clear = has_text.then(|| {
            round_button("clear-search", rows::CLOSE, "Clear search")
                .on_click(cx.listener(|this, _, window, cx| this.clear_search(window, cx)))
        });
        div()
            .h_flex()
            .flex_none()
            .min_h(px(56.))
            .px_1()
            .gap_1()
            .text_size(text(px(17.), cx))
            .child(back)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search.input)
                        .appearance(false)
                        .aria_label("Search chats"),
                ),
            )
            .children(slow)
            .children(clear)
    }

    pub(crate) fn search_results(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let (searched, found) = self.search.found.as_ref()?;
        let colours = *palette(cx);
        let content =
            match found {
                Err(reason) => {
                    let message = format!("The search failed. {reason}");
                    vec![
                        problem("search", message, cx)
                            .px(px(12.))
                            .py_2()
                            .into_any_element(),
                        div()
                            .px(px(12.))
                            .child(quiet_button("search-again", "Try again", cx).on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.search.input.update(cx, |input, cx| {
                                        input.focus(window, cx);
                                    });
                                    this.search(cx);
                                }),
                            ))
                            .into_any_element(),
                    ]
                }
                Ok(found) => self.found_chats(found, cx),
            };
        let content = if content.is_empty() {
            let message = SharedString::from(format!("Nothing found for “{searched}”"));
            vec![
                div()
                    .id("nothing-found")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .px(px(12.))
                    .py_2()
                    .text_color(colours.muted)
                    .child(message)
                    .into_any_element(),
            ]
        } else {
            content
        };
        let results = div()
            .id("search-results")
            .test_support()
            .key_context(CONTEXT)
            .role(Role::Region)
            .aria_label("Search results")
            .v_flex()
            .size_full()
            .overflow_y_scroll()
            .px(px(8.))
            .pb(px(8.))
            .on_action(cx.listener(|this, _: &ClearSearch, window, cx| {
                this.clear_search(window, cx);
            }))
            .children(content);
        Some(results)
    }

    fn found_chats(&self, found: &[Found], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let chats = self.chats.read(cx);
        let listed: Vec<&ChatSummary> = chats.list().into_iter().flatten().collect();
        let mut by_chat: Vec<(ChatSummary, Vec<&Found>)> = Vec::new();
        for find in found {
            let known = by_chat.iter_mut().find(|(chat, _)| chat.chat == find.chat);
            if let Some((_, finds)) = known {
                finds.push(find);
                continue;
            }

            let summary = listed.iter().find(|summary| summary.chat == find.chat);
            if let Some(summary) = summary {
                by_chat.push(((*summary).clone(), vec![find]));
            }
        }

        let network = self.view.read(cx).network(cx);
        let groups = network.map(Network::groups).unwrap_or_default();
        let colours = *palette(cx);
        let is_touch = touch::is_on(cx);
        let mut shown = Vec::new();
        for (summary, finds) in by_chat {
            let chat = summary.chat;
            let title = chat_title(&summary);
            let group = group_of(summary.group, groups);
            let name = match group {
                Some((_, group)) => format!("{title}, {}", group.name),
                None => title.to_string(),
            };
            let symbol = group.map(|(id, group)| symbol(*id, group, cx));
            let matches = finds
                .iter()
                .filter(|find| find.source == Source::Title)
                .find(|find| title.starts_with(&find.extract.text))
                .map(|find| find.extract.matches.clone())
                .unwrap_or_default();
            let heading = list_entry(("found-chat", shown.len()), name, false, cx)
                .mt(px(8.))
                .px(px(8.))
                .gap(px(8.))
                .font_semibold()
                .text_color(colours.text)
                .when(is_touch, |this| {
                    this.min_h(touch::PRESSED).mt_1().px_3().gap_3()
                })
                .children(symbol)
                .child(div().flex_1().min_w_0().truncate().child(marked(
                    title.to_string(),
                    matches,
                    cx,
                )))
                .on_click(cx.listener(move |this, _, window, cx| this.open(chat, window, cx)));
            shown.push(heading.into_any_element());

            for find in finds {
                let speaker = match find.source {
                    Source::Title => continue,
                    Source::Person => "You: ",
                    Source::Agent => "Agent: ",
                };
                let line = format!("{speaker}{}", find.extract.text);
                let matches = find.extract.matches.iter();
                let matches = matches
                    .map(|place| place.start + speaker.len()..place.end + speaker.len())
                    .collect();
                let entry = find.entry;
                let is_opened = self.search.opened == Some((chat, entry));
                let found = list_entry(("found", shown.len()), line.clone(), is_opened, cx)
                    .pt(px(6.))
                    .pr(px(8.))
                    .pb(px(7.))
                    .pl(px(34.))
                    .text_size(text(px(13.), cx))
                    .line_height(text(px(18.), cx))
                    .when(is_touch, |this| {
                        this.min_h(touch::PRESSED)
                            .py_2()
                            .pr_3()
                            .pl(px(48.))
                            .text_size(text(px(15.), cx))
                            .line_height(text(px(22.), cx))
                    })
                    .when(!is_opened, |this| this.text_color(colours.muted))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .line_clamp(2)
                            .child(marked(line, matches, cx)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_at(chat, entry, window, cx);
                        this.search.opened = Some((chat, entry));
                    }));
                shown.push(found.into_any_element());
            }
        }

        shown
    }
}

fn searching() -> impl IntoElement {
    div()
        .id("searching")
        .test_support()
        .role(Role::Status)
        .aria_label("Searching")
        .flex_none()
        .child(Spinner::new().small())
}

fn marked(text: String, matches: Vec<Range<usize>>, cx: &App) -> StyledText {
    let colours = palette(cx);
    let style = HighlightStyle {
        background_color: Some(colours.banner),
        color: Some(colours.on_banner),
        font_weight: Some(FontWeight::SEMIBOLD),
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            ..UnderlineStyle::default()
        }),
        ..HighlightStyle::default()
    };
    let mut end = 0;
    let mut highlights = Vec::new();
    for place in matches {
        let is_in_text = place.start >= end
            && place.start < place.end
            && text.is_char_boundary(place.start)
            && text.is_char_boundary(place.end);
        if is_in_text {
            end = place.end;
            highlights.push((place, style));
        }
    }

    StyledText::new(text).with_highlights(highlights)
}
