//! What stands beside an agent: its duty, its memories, its files and its
//! instructions.

use std::collections::HashMap;

use gpui_kit::{
    base::ObservedElement,
    component::{
        FocusableExt, StyledExt, TitleBar,
        button::{Button, ButtonVariants},
        input::TextareaState,
    },
    prelude::FluentBuilder,
    *,
};
use swarm_protocol::{action::Action, id::AgentId};
use ui_appearance::{
    TextBox, focus_line, icon_button, main_button, palette, quiet_button, row, text,
};

use crate::{
    duty_form::DutyForm,
    files::Files,
    icons,
    memories::{self, Memories},
    parts::{HEADER, bar},
    shown::{Page, Shown},
    swarm::Swarm,
    words,
};

pub const WIDTH: Pixels = px(340.);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Duty,
    Memories,
    Files,
    Instructions,
}

const TABS: [(Tab, &str); 4] = [
    (Tab::Duty, "Duty"),
    (Tab::Memories, "Memories"),
    (Tab::Files, "Files"),
    (Tab::Instructions, "Instructions"),
];

pub struct Panel {
    swarm: Entity<Swarm>,
    shown: Entity<Shown>,
    agent: Option<AgentId>,
    tab: Tab,
    instructions: Entity<TextareaState>,
    /// The instructions as they were when they were put in the field.
    written: String,
    /// Only while they show.
    memories: Option<Entity<Memories>>,
    /// Instructions that were not saved, with what they were written over.
    unsaved: HashMap<AgentId, (String, String)>,
    files: Option<Entity<Files>>,
}

impl Panel {
    pub fn new(
        swarm: Entity<Swarm>,
        shown: Entity<Shown>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_in(&swarm, window, |this, _, window, cx| {
            this.follow_instructions(window, cx);
            this.open_files(cx);
            cx.notify();
        })
        .detach();
        let instructions = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("Who it is, and how it works in every round")
        });
        Self {
            swarm,
            shown,
            agent: None,
            tab: Tab::Duty,
            instructions,
            written: String::new(),
            memories: None,
            unsaved: HashMap::new(),
            files: None,
        }
    }

    pub fn show(&mut self, agent: AgentId, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent == Some(agent) {
            return;
        }

        let typed = self.instructions.read(cx).value().to_string();
        if let Some(before) = self.agent.filter(|_| typed != self.written) {
            self.unsaved.insert(before, (typed, self.written.clone()));
        }

        self.agent = Some(agent);
        self.files = None;
        let saved = self.swarm.read(cx).saved_instructions(agent).to_owned();
        let unsaved = self.unsaved.remove(&agent);
        let (typed, written) = unsaved.unwrap_or_else(|| (saved.clone(), saved));
        self.put(typed, written, window, cx);
        self.open_files(cx);
        cx.notify();
    }

    fn put(&mut self, typed: String, written: String, window: &mut Window, cx: &mut Context<Self>) {
        self.written = written;
        self.instructions
            .update(cx, |field, cx| field.set_value(typed, window, cx));
    }

    /// Shows a change from elsewhere, unless the person is writing one.
    fn follow_instructions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = self.agent else {
            return;
        };

        let saved = self.swarm.read(cx).saved_instructions(agent).to_owned();
        let typed = self.instructions.read(cx).value().to_string();
        if typed == self.written && saved != typed.trim() {
            self.put(saved.clone(), saved, window, cx);
        } else if typed.trim() == saved {
            self.written = typed;
        }
    }

    fn open_memories(&mut self, cx: &mut Context<Self>) {
        if self.tab != Tab::Memories {
            self.memories = None;
        } else if self.memories.is_none() {
            let chats = self.swarm.read(cx).chats().clone();
            let memories = cx.new(|cx| Memories::new(chats, cx));
            cx.observe(&memories, |_, _, cx| cx.notify()).detach();
            self.memories = Some(memories);
        }
    }

    /// Shows the files of the agent, from the machine that has its chat now.
    fn open_files(&mut self, cx: &mut Context<Self>) {
        let Some(agent) = self.agent.filter(|_| self.tab == Tab::Files) else {
            return;
        };

        let swarm = self.swarm.read(cx);
        let chats = swarm.chats().clone();
        let chat = swarm.book().agent(agent).map(|agent| agent.chat);
        let summary = chat.and_then(|chat| chats.read(cx).summary(chat));
        let machine = summary.and_then(|summary| summary.machine.clone());
        let is_open = self.files.as_ref().is_some_and(|files| {
            let files = files.read(cx);
            files.agent == agent && files.machine == machine
        });
        if !is_open {
            self.files = Some(cx.new(|cx| Files::new(chats, agent, machine, cx)));
        }
    }

    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let tabs = TABS.map(|(tab, name)| {
            let is_open = self.tab == tab;
            let button = Button::new(name)
                .ghost()
                .focus_ring(false)
                .h(row(px(30.), cx))
                .px(px(9.))
                .rounded(px(7.))
                .text_size(text(px(13.), cx))
                .text_color(if is_open { colours.text } else { colours.muted })
                .when(is_open, |this| this.bg(colours.selected).font_semibold())
                .toggled(is_open)
                .label(name)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tab = tab;
                    this.open_memories(cx);
                    this.open_files(cx);
                    cx.notify();
                }));
            focus_line(button, cx)
        });
        TitleBar::new()
            .h(HEADER)
            .px(px(10.))
            .border_b_0()
            .bg(colours.side)
            .child(
                div().relative().flex_1().h_full().child(
                    div()
                        .absolute()
                        .size_full()
                        .h_flex()
                        .child(
                            div()
                                .id("tabs")
                                .h_flex()
                                .flex_1()
                                .min_w_0()
                                .overflow_x_scroll()
                                .children(tabs.map(|tab| tab.flex_none())),
                        )
                        .child(close_button(&self.shown, cx).flex_none()),
                ),
            )
    }

    fn duty(&self, agent: AgentId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let swarm = self.swarm.read(cx);
        let kept = swarm.book().agents.get(&agent)?;
        let duty = &kept.value.duty;
        let used = kept.value.used_on(swarm.now());
        let share = words::share(used, duty.tokens_a_day);
        let places = words::places(&duty.works_on, |machine| swarm.machine_name(machine, cx));
        let route = swarm.route_name(swarm.route(agent, cx), cx);
        let tokens = if swarm.book().reports_tokens(agent) {
            let tokens = words::tokens_of(used, duty.tokens_a_day);
            line("Tokens today", tokens.clone(), cx).child(
                div()
                    .absolute()
                    .left(px(116.))
                    .right_0()
                    .bottom(px(-3.))
                    .child(bar(tokens, share, px(5.), cx)),
            )
        } else {
            let limit = words::tokens(duty.tokens_a_day);
            let unknown = format!(
                "Unknown. This agent does not report them, so its limit of {limit} cannot be checked."
            );
            line("Tokens today", unknown, cx)
        };
        let is_paused = kept.value.paused;
        let (list, form) = (self.shown.clone(), self.swarm.clone());
        let open = self.shown.clone();
        let is_picked = self.shown.read(cx).picked == Some(agent);
        let open_name = format!("Open {}", kept.value.name);
        let lines = div()
            .v_flex()
            .px_4()
            .text_size(text(px(13.), cx))
            .child(line("Duty", duty.text.clone(), cx))
            .child(line("Runs", words::runs(duty), cx))
            .child(line("Works on", places, cx))
            .child(line("May start", words::may_start(duty.may_start), cx))
            .child(line("Route", route, cx))
            .child(tokens);
        let pause = if is_paused {
            ("Resume", Action::Resume { agent })
        } else {
            ("Pause", Action::Pause { agent })
        };
        let buttons = (!kept.value.is_archived()).then(|| {
            div()
                .h_flex()
                .flex_wrap()
                .gap_2()
                .px_4()
                .pt_5()
                .child(
                    quiet_button("edit-duty", "Edit duty", cx).on_click(move |_, window, cx| {
                        DutyForm::open_known(form.clone(), list.clone(), agent, window, cx);
                    }),
                )
                .child(quiet_button("pause", pause.0, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let action = pause.1.clone();
                        this.swarm.update(cx, |swarm, cx| swarm.act(action, cx));
                    },
                )))
        });
        let open = is_picked.then(|| {
            div().flex().px_4().pt_4().child(
                main_button("open-agent", open_name, cx)
                    .max_w_full()
                    .on_click(move |_, _, cx| {
                        open.update(cx, |shown, cx| shown.go(Page::Agent(agent), cx));
                    }),
            )
        });
        Some(
            div()
                .id("duty")
                .size_full()
                .overflow_y_scroll()
                .pb_4()
                .child(lines)
                .children(buttons)
                .children(open)
                .into_any_element(),
        )
    }

    fn instructions(&self, agent: AgentId, cx: &mut Context<Self>) -> AnyElement {
        let field = self.instructions.clone();
        div()
            .v_flex()
            .size_full()
            .gap_3()
            .px_4()
            .pb_4()
            .child(TextBox::of_lines("Instructions", &self.instructions).height(px(320.)))
            .child(
                div()
                    .flex()
                    .child(
                        main_button("save-instructions", "Save", cx).on_click(cx.listener(
                            move |this, _, _, cx| {
                                let instructions = field.read(cx).value().trim().to_owned();
                                let action = Action::ChangeInstructions {
                                    agent,
                                    instructions,
                                };
                                this.swarm.update(cx, |swarm, cx| swarm.act(action, cx));
                            },
                        )),
                    ),
            )
            .into_any_element()
    }
}

/// One part of a duty, with its name before it.
fn line(
    name: &'static str,
    value: impl Into<SharedString>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let value = value.into();
    div()
        .id(name)
        .test_support()
        .role(Role::Label)
        .aria_label(format!("{name}: {value}"))
        .relative()
        .flex()
        .gap_3()
        .py(px(7.))
        .child(
            div()
                .flex_none()
                .w(px(104.))
                .text_color(palette(cx).muted)
                .child(name),
        )
        .child(div().flex_1().min_w_0().child(value))
}

pub fn close_button(shown: &Entity<Shown>, cx: &App) -> Button {
    let shown = shown.clone();
    icon_button("close-panel", icons::CLOSE, "Close side panel", cx)
        .on_click(move |_, _, cx| shown.update(cx, |shown, cx| shown.set_panel(false, cx)))
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let agent = self.agent;
        let content = agent.and_then(|agent| match self.tab {
            Tab::Duty => self.duty(agent, cx),
            Tab::Memories => {
                let swarm = self.swarm.read(cx);
                let memories = self.memories.as_ref()?.read(cx);
                let agent = swarm.book().agent(agent)?;
                Some(memories::list(memories, agent, swarm.now(), cx))
            }
            Tab::Files => self.files.clone().map(IntoElement::into_any_element),
            Tab::Instructions => Some(self.instructions(agent, cx)),
        });
        div()
            .v_flex()
            .size_full()
            .child(self.tabs(cx))
            .child(div().flex_1().min_h_0().children(content))
    }
}
