//! The walkthrough that the agent wrote: the change in the order to read it.

use std::collections::HashSet;

use gpui_kit::{
    component::{
        Sizable, StyledExt, WindowExt,
        button::Button,
        input::{InputEvent, InputState},
        menu::DropdownMenu,
        notification::Notification,
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    id::{ChatId, Timestamp},
    log::Status,
};
use ui_appearance::{palette, row, text};
use ui_chat::images::Message;
use workspaces_protocol::{
    git::{FileDiff, Reply, Request},
    record::{Walkthrough, WalkthroughStep},
};

use crate::{
    changes::{Leave, back_button},
    code::{Code, Place, Rows},
    git_panel::{empty, waiting},
    icons::{self, icon},
    reach::Reach,
    servers::ODD_ANSWER,
    widgets::{
        entry, heading, link, main_button, one_line, picture_button, problem, quiet, text_box,
        title,
    },
    window::WorkspacesWindow,
};

const FITS_STEPS: Pixels = px(860.);
const REQUEST: &str = "Write a walkthrough of the changes that are not committed yet, \
                       with the write_walkthrough tool.";

pub struct WalkthroughPage {
    reach: Reach,
    chat: ChatId,
    /// The one whose diffs were read.
    shown: Option<Timestamp>,
    diffs: Option<Result<Vec<FileDiff>, String>>,
    step: usize,
    done: HashSet<usize>,
    code: Option<Code>,
    answer: Entity<InputState>,
    asked: Option<Asked>,
}

/// The agent was asked to write one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Waiting,
    Working,
    /// It stopped without writing one.
    InVain,
}

impl EventEmitter<Leave> for WalkthroughPage {}

impl WalkthroughPage {
    /// Asks the agent for a walkthrough if there is none.
    pub fn new(reach: Reach, chat: ChatId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let answer =
            cx.new(|cx| InputState::new(window, cx).placeholder("Tell the agent what to change"));
        cx.subscribe_in(
            &answer,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.send_answer(window, cx);
                }
            },
        )
        .detach();
        cx.observe(&reach.servers, |this, _, cx| this.follow(cx))
            .detach();
        cx.observe(&reach.chats, |this, _, cx| this.follow_agent(cx))
            .detach();
        let mut this = Self {
            reach,
            chat,
            shown: None,
            diffs: None,
            step: 0,
            done: HashSet::new(),
            code: None,
            answer,
            asked: None,
        };
        this.follow(cx);
        if this.shown.is_none() {
            this.ask(cx);
        }

        this
    }

    fn walkthrough<'a>(&self, cx: &'a App) -> Option<&'a Walkthrough> {
        let summary = self.reach.chats.read(cx).summary(self.chat);
        let group = summary.and_then(|summary| summary.group);
        let records = self.reach.servers.read(cx).records();
        records.walkthrough(group, self.chat)
    }

    /// Shows a walkthrough that is new.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(walkthrough) = self.walkthrough(cx) else {
            return;
        };
        if self.shown == Some(walkthrough.at) {
            return;
        }

        let (at, scope) = (walkthrough.at, walkthrough.scope.clone());
        self.shown = Some(at);
        self.asked = None;
        self.diffs = None;
        self.code = None;
        self.step = 0;
        self.done.clear();
        let answer = self.reach.git(self.chat, Request::DiffAll(scope), cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.shown == Some(at) {
                    this.diffs = Some(match answer {
                        Ok(Reply::Diffs(diffs)) => Ok(diffs),
                        Ok(_) => Err(ODD_ANSWER.to_owned()),
                        Err(message) => Err(message),
                    });
                    this.read_step(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn follow_agent(&mut self, cx: &mut Context<Self>) {
        let summary = self.reach.chats.read(cx).summary(self.chat);
        let is_working =
            summary.is_some_and(|summary| !matches!(summary.status, Status::Idle | Status::Failed));
        let next = match (self.asked, is_working) {
            (Some(Asked::Waiting), true) => Some(Asked::Working),
            (Some(Asked::Working), false) => Some(Asked::InVain),
            _ => return,
        };
        self.asked = next;
        cx.notify();
    }

    fn ask(&mut self, cx: &mut Context<Self>) {
        self.asked = Some(Asked::Waiting);
        self.send(REQUEST.to_owned(), cx);
        cx.notify();
    }

    fn send(&self, text: String, cx: &mut Context<Self>) {
        let message = Message {
            text,
            images: Vec::new(),
        };
        let chat = self.chat;
        self.reach
            .chats
            .update(cx, |chats, cx| chats.send(chat, message, cx));
    }

    fn send_answer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.answer.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }

        self.send(text, cx);
        self.answer
            .update(cx, |input, cx| input.set_value("", window, cx));
        let sent = Notification::success("Sent to the agent").border_0();
        window.push_notification(sent, cx);
    }

    /// Puts the place of a hunk in the answer.
    fn add_note(&mut self, place: &Place, window: &mut Window, cx: &mut Context<Self>) {
        let written = self.answer.read(cx).value();
        let gap = if written.is_empty() { "" } else { " " };
        let lines = place.lines.to_lowercase();
        let text = format!("{written}{gap}{}, {lines}: ", place.path);
        self.answer.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
    }

    fn show_step(&mut self, step: usize, cx: &mut Context<Self>) {
        self.step = step;
        self.read_step(cx);
    }

    fn read_step(&mut self, cx: &mut Context<Self>) {
        let step = self.walkthrough(cx).and_then(|walkthrough| {
            let step = steps(walkthrough).nth(self.step);
            step.cloned()
        });
        self.code = match (step, &self.diffs) {
            (Some(step), Some(Ok(diffs))) => Some(Code::new(rows_of(&step, diffs))),
            _ => None,
        };
        cx.notify();
    }

    fn sections(&self, walkthrough: &Walkthrough, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let colours = *palette(cx);
        let mut rows = Vec::new();
        let mut index = 0;
        for section in &walkthrough.sections {
            let head = heading(section.title.clone(), cx);
            rows.push(head.px(px(14.)).pt(px(10.)).pb(px(3.)).into_any_element());
            for step in &section.steps {
                let place = index;
                index += 1;
                let is_done = self.done.contains(&place);
                let label = if is_done {
                    format!("{index}. {}, read", step.title)
                } else {
                    format!("{index}. {}", step.title)
                };
                let sign = if is_done {
                    icon(icons::CHECK)
                        .size(px(15.))
                        .text_color(colours.good)
                        .into_any_element()
                } else {
                    div()
                        .text_color(colours.muted)
                        .child(index.to_string())
                        .into_any_element()
                };
                let row = link(("step", place), label, place == self.step, cx)
                    .min_h(row(px(36.), cx))
                    .mx(px(6.))
                    .px(px(10.))
                    .gap(px(9.))
                    .text_size(text(px(13.), cx))
                    .child(div().w(px(22.)).flex_none().child(sign))
                    .child(div().min_w_0().child(step.title.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| this.show_step(place, cx)));
                rows.push(row.into_any_element());
            }
        }

        rows
    }

    fn body(
        &self,
        walkthrough: &Walkthrough,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let count = steps(walkthrough).count();
        let Some(step) = steps(walkthrough).nth(self.step) else {
            return empty("This walkthrough has no steps", cx).into_any_element();
        };

        let this = cx.weak_entity();
        let note = move |place: &Place, cx: &App| {
            let (this, place) = (this.clone(), place.clone());
            let id = ElementId::Name(format!("note-{}-{}", place.path, place.hunk).into());
            let button = quiet(id, "Add a note", cx).h(row(px(24.), cx));
            let button: Button = button.on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.add_note(&place, window, cx));
            });
            Some(button)
        };
        let code = match (&self.diffs, &self.code) {
            (Some(Err(message)), _) => div()
                .p(px(14.))
                .child(problem("walkthrough", message.clone(), cx))
                .into_any_element(),
            (_, Some(code)) => code.show(note).into_any_element(),
            _ => waiting().into_any_element(),
        };
        let key = step.is_key.then(|| {
            div()
                .flex_none()
                .px(px(8.))
                .py(px(1.))
                .rounded(px(6.))
                .bg(colours.accent.opacity(0.16))
                .text_size(text(px(12.), cx))
                .text_color(colours.accent)
                .child("Key change")
        });
        let place = self.step;
        let back = (place > 0).then(|| {
            quiet("step-back", "Back", cx)
                .h(row(px(38.), cx))
                .on_click(cx.listener(move |this, _, _, cx| this.show_step(place - 1, cx)))
        });
        let is_last = place + 1 == count;
        let next = main_button("step-next", if is_last { "Done" } else { "Next step" })
            .h(row(px(38.), cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.done.insert(place);
                if is_last {
                    cx.emit(Leave::ToChat);
                } else {
                    this.show_step(place + 1, cx);
                }
            }));
        let right = div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .id("step-text")
                    .v_flex()
                    .flex_none()
                    .max_h(relative(0.4))
                    .overflow_y_scroll()
                    .gap(px(6.))
                    .px(px(20.))
                    .pt(px(6.))
                    .pb(px(14.))
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .gap(px(10.))
                            .text_size(text(px(18.), cx))
                            .font_semibold()
                            .child(div().min_w_0().child(step.title.clone()))
                            .children(key),
                    )
                    .child(step.text.clone()),
            )
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .bg(colours.code)
                    .child(code),
            )
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(12.))
                    .child(
                        text_box("Tell the agent what to change", &self.answer, cx)
                            .flex_1()
                            .min_w_0(),
                    )
                    .children(back)
                    .child(next),
            );
        let fits = window.viewport_size().width >= FITS_STEPS;
        div()
            .flex()
            .size_full()
            .min_h_0()
            .when(fits, |this| {
                this.child(
                    div()
                        .id("steps")
                        .v_flex()
                        .w(px(240.))
                        .flex_none()
                        .h_full()
                        .overflow_y_scroll()
                        .children(self.sections(walkthrough, cx)),
                )
            })
            .child(right)
            .into_any_element()
    }

    /// What shows while there is no walkthrough.
    fn wait(&self, cx: &mut Context<Self>) -> Div {
        let whole = div()
            .size_full()
            .v_flex()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .p(px(20.));
        if self.asked == Some(Asked::InVain) {
            return whole
                .child(problem(
                    "no-walkthrough",
                    "The agent wrote no walkthrough",
                    cx,
                ))
                .child(
                    quiet("ask-again", "Ask again", cx)
                        .on_click(cx.listener(|this, _, _, cx| this.ask(cx))),
                );
        }

        const WRITING: &str = "The agent is writing the walkthrough";
        whole.child(
            div()
                .id("writing")
                .test_support()
                .role(Role::Status)
                .aria_label(WRITING)
                .h_flex()
                .gap(px(10.))
                .text_color(palette(cx).muted)
                .child(Spinner::new().small())
                .child(one_line(WRITING)),
        )
    }
}

fn steps(walkthrough: &Walkthrough) -> impl Iterator<Item = &WalkthroughStep> {
    let sections = walkthrough.sections.iter();
    sections.flat_map(|section| &section.steps)
}

fn rows_of(step: &WalkthroughStep, diffs: &[FileDiff]) -> Rows {
    step.changes.iter().fold(Rows::default(), |rows, change| {
        let rows = rows.file(&change.path);
        match diffs.iter().find(|diff| diff.path == change.path) {
            Some(diff) => rows.hunks(diff, &change.hunks, true),
            None => rows.note("This file has not changed since then"),
        }
    })
}

impl Render for WalkthroughPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let walkthrough = self.walkthrough(cx).cloned();
        let shown = walkthrough.filter(|_| self.asked.is_none());
        let this = cx.entity();
        let menu = shown.is_some().then(|| {
            let label = "More for this walkthrough";
            picture_button("walkthrough-menu", icons::MORE, label).dropdown_menu_with_anchor(
                Anchor::TopRight,
                move |menu, _, _| {
                    let this = this.clone();
                    menu.item(entry("Write it again", icons::EDIT, move |_, cx| {
                        this.update(cx, |this, cx| this.ask(cx));
                    }))
                },
            )
        });
        let head = div()
            .h_flex()
            .w_full()
            .gap(px(10.))
            .child(back_button().on_click(cx.listener(|_, _, _, cx| cx.emit(Leave::ToChat))))
            .child(title("Walkthrough", px(16.), cx))
            .child(div().flex_1())
            .children(menu);
        let body = match &shown {
            Some(walkthrough) => self.body(walkthrough, window, cx),
            None => self.wait(cx).into_any_element(),
        };
        div()
            .v_flex()
            .size_full()
            .child(WorkspacesWindow::title_bar(head, cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}
