//! What only the person can decide, and what an agent tidied.

use gpui_kit::{component::StyledExt, *};
use memory_protocol::{
    connected::{AppKey, ConnectedApp},
    memory::{Ask, Memory, Question, Tidying},
    message::{Answer, Request},
};
use ui_appearance::{list_entry, main_button, palette, quiet_button, text, times};

use crate::{
    inline,
    widgets::{list_heading, nothing, small, tile},
    window::{Layout, MemoriesWindow, Page},
    words::{self, Names, clock, last_tidied, sentence},
};

/// What a card says, with the answers to it. The first is the main one.
struct Card<'a> {
    title: String,
    options: Vec<(&'a Memory, String)>,
    answers: Vec<(String, Answer)>,
}

impl MemoriesWindow {
    pub(crate) fn to_check(&self, layout: Layout, cx: &Context<Self>) -> AnyElement {
        let questions = self.memories.read(cx).questions();
        let cards = questions.into_iter().filter_map(|question| {
            let card = self.card(question, cx)?;
            Some(self.show_card(question, card, cx))
        });
        let apps = self.memories.read(cx).waiting_apps(self.time());
        let apps = apps
            .into_iter()
            .map(|(key, app)| self.app_card(key, app, cx));
        let cards: Vec<_> = apps.chain(cards).collect();
        let nothing = cards.is_empty().then(|| nothing("Nothing to check", cx));
        let tidied = self.tidied(cx);
        div()
            .v_flex()
            .size_full()
            .child(self.page_bar("To check", None, None, layout, cx))
            .child(
                div()
                    .id("questions")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb(px(24.))
                    .children(nothing)
                    .children(cards)
                    .children(tidied),
            )
            .into_any_element()
    }

    fn card<'a>(&self, question: &Question, cx: &'a App) -> Option<Card<'a>> {
        let memories = self.memories.read(cx);
        let now = self.now();
        let learned = |memory: &Memory, more: Option<&String>| {
            let day = times::day(memory.learned.at.0, &now);
            let more = more.map_or_else(String::new, |more| format!(" {}", sentence(more)));
            let stop = if more.is_empty() { "" } else { "." };
            format!("Learned {day}{stop}{more}")
        };
        Some(match &question.ask {
            Ask::Disagree(sides) => {
                let mut options = Vec::new();
                let mut answers = Vec::new();
                for side in sides {
                    let memory = memories.memory(side.memory)?;
                    options.push((memory, learned(memory, side.note.as_ref())));
                    let keep = Answer::Keep(side.memory);
                    answers.push((memory.learned.at, (format!("Keep {}", side.label), keep)));
                }

                answers.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
                let answers = answers.into_iter().map(|(_, answer)| answer);
                let both = ("Keep both".to_owned(), Answer::KeepAll);
                Card {
                    title: "These two disagree".to_owned(),
                    options,
                    answers: answers.chain([both]).collect(),
                }
            }
            Ask::NoLongerTrue { memory, reason } => {
                let memory = memories.memory(*memory)?;
                Card {
                    title: "No longer true?".to_owned(),
                    options: vec![(memory, learned(memory, Some(reason)))],
                    answers: vec![
                        ("Forget".to_owned(), Answer::Forget),
                        ("Keep".to_owned(), Answer::KeepAll),
                    ],
                }
            }
            Ask::ForEveryGroup { memory } => {
                let memory = memories.memory(*memory)?;
                let who = memories.chat(question.by).unwrap_or("An agent");
                let group = memories.place(memory.filed.place);
                Card {
                    title: format!("{who} wants every group to know this"),
                    options: vec![(memory, format!("Only {group} knows it now"))],
                    answers: vec![
                        ("Allow".to_owned(), Answer::Allow),
                        ("Deny".to_owned(), Answer::Deny),
                    ],
                }
            }
        })
    }

    fn app_card(&self, key: &AppKey, app: &ConnectedApp, cx: &Context<Self>) -> AnyElement {
        const WHAT_IT_MAY: &str = "Its agents can read and add memories, within the access of their group. It keeps a copy of every memory that this computer may use.";
        let about = div()
            .id("asking")
            .test_support()
            .role(Role::Paragraph)
            .aria_label(format!("{} {WHAT_IT_MAY}", app.address))
            .v_flex()
            .min_w_0()
            .overflow_hidden()
            .px_3()
            .py(px(9.))
            .rounded(px(8.))
            .bg(palette(cx).code)
            .child(app.address.clone())
            .child(small(WHAT_IT_MAY, cx));
        let answers = [("allow", "Allow", true), ("deny", "Deny", false)];
        let answers = answers.map(|(id, name, is_allowed)| {
            let button = ElementId::Name(format!("{key}-{id}").into());
            let button = match is_allowed {
                true => main_button(button, name, cx),
                false => quiet_button(button, name, cx),
            };
            let app = key.clone();
            button
                .max_w_full()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let app = app.clone();
                    this.ask(Request::AnswerApp { app, is_allowed }, cx);
                }))
        });
        let title = format!("Allow {} to use your memories?", app.name);
        framed(
            ElementId::Name(format!("app-{key}").into()),
            title.into(),
            [about],
            answers,
            cx,
        )
    }

    fn show_card(&self, question: &Question, card: Card<'_>, cx: &Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let id = question.id;
        let options = card.options.into_iter().map(|(memory, note)| {
            let (shown, code) = inline::split_code(&memory.text);
            let name = format!("{shown} {note}");
            div()
                .id(ElementId::Name(format!("{id}-{}", memory.id).into()))
                .test_support()
                .role(Role::Paragraph)
                .aria_label(name)
                .v_flex()
                .px_3()
                .py(px(9.))
                .rounded(px(8.))
                .bg(colours.code)
                .child(inline::show(shown, code, Vec::new(), cx))
                .child(small(note, cx))
        });
        let answers = card.answers.into_iter().enumerate();
        let answers = answers.map(|(index, (name, answer))| {
            let button = ElementId::Name(format!("{id}-answer-{index}").into());
            let button = match index {
                0 => main_button(button, name, cx),
                _ => quiet_button(button, name, cx),
            };
            button
                .max_w_full()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let question = id;
                    this.ask(Request::Answer { question, answer }, cx);
                }))
        });
        framed(
            ElementId::Name(format!("question-{id}").into()),
            card.title.into(),
            options,
            answers,
            cx,
        )
    }

    /// What was tidied on the last day on which anything was.
    fn tidied(&self, cx: &Context<Self>) -> Option<Div> {
        let memories = self.memories.read(cx);
        let now = self.now();
        let (day, tidied) = last_tidied(memories.everything().tidied.values(), &now)?;
        let first = tidied.first()?.by;
        let is_by_one = tidied.iter().all(|tidied| tidied.by == first);
        let by = memories.chat(first).filter(|_| is_by_one);
        let by = by.map_or_else(String::new, |by| format!(" by {by}"));
        let heading = format!("Tidied{by} {day}, UTC");
        let rows = tidied.into_iter().map(|tidied| {
            let what = words::tidied(tidied);
            let into = match tidied.what {
                Tidying::Joined { into, .. } => memories.memory(into).map(|memory| memory.id),
                Tidying::Forgot { .. } => None,
            };
            let id = ElementId::Name(format!("tidied-{}", tidied.id).into());
            list_entry(
                id,
                what.clone(),
                into.is_some() && self.selected == into,
                cx,
            )
            .text_color(palette(cx).text)
            .items_start()
            .gap_3()
            .mx(px(12.))
            .px(px(12.))
            .py(px(9.))
            .child(tile(tidied.place, memories, cx))
            .child(div().flex_1().min_w_0().child(what))
            .child(small(clock(tidied.at, &now), cx).flex_none())
            .on_click(cx.listener(move |this, _, window, cx| match into {
                Some(memory) => this.open(memory, window, cx),
                None => this.show(Page::Forgotten, window, cx),
            }))
        });
        let rows: Vec<_> = rows.collect();
        Some(
            div()
                .v_flex()
                .flex_none()
                .child(list_heading(heading, cx).px(px(24.)).pt_3().pb(px(6.)))
                .children(rows),
        )
    }
}

/// A card with a question for the person, and the answers to it.
fn framed(
    id: ElementId,
    title: SharedString,
    about: impl IntoIterator<Item = impl IntoElement>,
    answers: impl IntoIterator<Item = impl IntoElement>,
    cx: &App,
) -> AnyElement {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(title.clone())
        .v_flex()
        .flex_none()
        .gap_2()
        .mx(px(24.))
        .mb_3()
        .px_4()
        .py(px(14.))
        .rounded(px(12.))
        .bg(palette(cx).raised)
        .child(
            div()
                .id("question")
                .test_support()
                .role(Role::Heading)
                .aria_level(2)
                .aria_label(title.clone())
                .text_size(text(px(14.), cx))
                .font_semibold()
                .child(title),
        )
        .children(about)
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .pt_1()
                .children(answers),
        )
        .into_any_element()
}
