//! The window: the list at the side, the page, and the panel beside it.

use std::{path::PathBuf, rc::Rc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme, StyledExt, Theme, TitleBar, WindowExt,
        button::Button,
        menu::{DropdownMenu, PopupMenuItem},
        notification::NotificationSettings,
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use jiff::ZonedDateTime;
use runtime_client::Remedy;
use runtime_protocol::id::ChatId;
use swarm_protocol::{action::Action, agent::Agent, id::AgentId, window::Reach};
use ui_appearance::{
    failure_notice, icon_button, main_button, palette, problem, quiet_button, sidebar, text,
};
use ui_chat::{
    chats::{Chats, Link},
    rows,
    transcript::Delivery,
    view::{ChatView, TEXT},
};

use crate::{
    agent::{AgentChat, agent_menu, current_round, needs_you, open_in_chats, round_title, rounds},
    duty_form::DutyForm,
    groups::groups,
    history::HistoryPage,
    icons::{self, icon},
    map::live_map,
    panel::{self, Panel},
    parts::{HEADER, picture_of, title},
    shown::{Page, Shown},
    sidebar::{all_talks, sidebar},
    swarm::{Deed, Refused, Swarm},
    talk::{self, TalkPage, members, talk_menu},
    usage::usage,
};

pub const NARROW: Pixels = px(640.);
/// From this width on, the panel stands beside the page by itself.
const WIDE: Pixels = px(1040.);
const MINUTE: Duration = Duration::from_secs(60);

pub struct SwarmWindow {
    chats: Entity<Chats>,
    swarm: Entity<Swarm>,
    shown: Entity<Shown>,
    chat: Entity<ChatView>,
    panel: Entity<Panel>,
    talk: Entity<TalkPage>,
    history: Entity<HistoryPage>,
    /// The chat that a start of the app named, until the book says which agent has it.
    wanted: Option<ChatId>,
}

impl SwarmWindow {
    /// `settings_program` is the app that changes the settings of Runtime. `now` is
    /// the clock and the time zone of what the agents say.
    pub fn new(
        chats: Entity<Chats>,
        swarm: Entity<Swarm>,
        settings_program: PathBuf,
        now: Rc<dyn Fn() -> ZonedDateTime>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let shown = cx.new(|_| Shown::default());
        let host = Rc::new(AgentChat {
            swarm: swarm.clone(),
            shown: shown.clone(),
        });
        let view = chats.clone();
        let chat = cx.new(|cx| ChatView::new(view, host, settings_program, now, window, cx));
        let panel = cx.new(|cx| Panel::new(swarm.clone(), shown.clone(), window, cx));
        let talk = cx.new(|cx| TalkPage::new(swarm.clone(), window, cx));
        let history = cx.new(|cx| HistoryPage::new(swarm.clone(), shown.clone(), cx));
        cx.observe_in(&swarm, window, |this, _, window, cx| {
            this.follow(window, cx)
        })
        .detach();
        cx.observe_in(&shown, window, |this, _, window, cx| {
            this.follow(window, cx)
        })
        .detach();
        cx.observe(&history, |_, _, cx| cx.notify()).detach();
        fit_notifications(window, cx);
        cx.observe_window_bounds(window, |_, window, cx| fit_notifications(window, cx))
            .detach();
        cx.on_focus_lost(window, |_, window, cx| window.blur(cx))
            .detach();
        window.blur(cx);
        cx.subscribe_in(&swarm, window, |this, _, refused: &Refused, window, cx| {
            this.show_refusal(refused, window, cx);
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(MINUTE).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
        Self {
            chats,
            swarm,
            shown,
            chat,
            panel,
            talk,
            history,
            wanted: None,
        }
    }

    /// Opens the chat, also before the book says which agent has it.
    pub fn open(&mut self, chat: ChatId, _: &mut Window, cx: &mut Context<Self>) {
        self.wanted = Some(chat);
        self.open_wanted(cx);
    }

    /// Shows the agent that has the wanted chat, once the book says which.
    fn open_wanted(&mut self, cx: &mut Context<Self>) {
        let Some(wanted) = self.wanted else {
            return;
        };
        let Some(agent) = self.swarm.read(cx).book().agent_of(wanted) else {
            return;
        };
        self.wanted = None;
        self.shown
            .update(cx, |shown, cx| shown.go(Page::Agent(agent), cx));
    }

    /// Opens what belongs to the page.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_wanted(cx);
        let page = self.shown.read(cx).page;
        let picked = self.shown.read(cx).picked;
        let agent = match page {
            Page::Agent(agent) => Some(agent),
            _ => picked,
        };
        if let Some(agent) = agent {
            self.panel
                .update(cx, |panel, cx| panel.show(agent, window, cx));
        }

        match page {
            Page::Agent(agent) => self.follow_chat(agent, cx),
            Page::Talk(talk) => {
                self.talk.update(cx, |page, cx| page.show(talk, window, cx));
            }
            _ => {}
        }

        self.chat.update(cx, |chat, cx| {
            chat.tell_in_front(cx);
            cx.notify();
        });
        cx.notify();
    }

    /// Opens the chat of an agent, and shows the round that the person is needed
    /// in or has just started.
    fn follow_chat(&mut self, agent: AgentId, cx: &mut Context<Self>) {
        let Some(chat) = self.chat_of(agent, cx) else {
            return;
        };

        if self.chats.read(cx).current() != Some(chat) {
            self.chats.update(cx, |chats, cx| chats.open(chat, cx));
        }

        if self.shown.read(cx).round.is_some() {
            return;
        }

        let swarm = self.swarm.read(cx);
        let known = self.chats.read(cx).chat(chat);
        let sent = known.and_then(|chat| {
            let mut waiting = chat.transcript.waiting().iter();
            waiting.find(|prompt| prompt.delivery == Delivery::Sending)
        });
        let asked = needs_you(agent, swarm, cx)
            .then(|| current_round(agent, swarm, cx))
            .flatten();
        if let Some(round) = sent.map(|prompt| prompt.id).or(asked) {
            self.shown.update(cx, |shown, cx| {
                shown.round = Some(round);
                cx.notify();
            });
        }
    }

    /// `None` until a machine has started it.
    fn chat_of(&self, agent: AgentId, cx: &App) -> Option<ChatId> {
        let chat = self.swarm.read(cx).book().agent(agent)?.chat;
        let is_there = self.chats.read(cx).summary(chat).is_some();
        is_there.then_some(chat)
    }

    fn show_refusal(&self, refused: &Refused, window: &mut Window, cx: &mut Context<Self>) {
        let title = match &refused.deed {
            Deed::SetStartRule(..) => "The group was not changed",
            Deed::Act(action) => refusal_title(action),
        };
        let (swarm, deed) = (self.swarm.clone(), refused.deed.clone());
        let notification =
            failure_notice(title, refused.message.clone()).action(move |_, _, cx| {
                let (swarm, deed) = (swarm.clone(), deed.clone());
                Button::new("try-again")
                    .label("Try again")
                    .on_click(cx.listener(move |notification, _, window, cx| {
                        swarm.update(cx, |swarm, cx| swarm.repeat(deed.clone(), cx));
                        notification.dismiss(window, cx);
                    }))
            });
        window.push_notification(notification, cx);
    }

    fn header(
        &self,
        page: Page,
        is_narrow: bool,
        has_controls: bool,
        panel_is_closed: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let list = self.shown.clone();
        let opener = self.shown.clone();
        let content = match page {
            Page::Map => vec![title("Map", px(16.), cx).flex_1().into_any_element()],
            Page::History => vec![title("History", px(16.), cx).flex_1().into_any_element()],
            Page::Talks => vec![title("All talks", px(16.), cx).into_any_element()],
            Page::Usage => vec![title("Usage and limits", px(16.), cx).into_any_element()],
            Page::Groups => vec![title("Groups", px(16.), cx).into_any_element()],
            Page::Agent(agent) => self.agent_header(agent, cx),
            Page::Talk(talk) => {
                let known = self.swarm.read(cx).book().talk(talk);
                let name = known.map_or("Deleted talk", |talk| talk.title.as_str());
                let name = SharedString::from(name.to_owned());
                let (swarm, shown) = (self.swarm.clone(), self.shown.clone());
                let more = icon_button("more", icons::MORE, "More for this talk", cx)
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                        talk_menu(menu, talk, &swarm, &shown, cx)
                    });
                vec![
                    title(name, px(16.), cx).flex_1().into_any_element(),
                    more.into_any_element(),
                ]
            }
        };
        let bar = div()
            .h_flex()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .gap(px(10.))
            .when(is_narrow, |this| {
                this.child(
                    icon_button("show-list", icons::MENU, "Agents and talks", cx).on_click(
                        move |_, _, cx| {
                            list.update(cx, |shown, cx| {
                                shown.list_in_front = true;
                                cx.notify();
                            });
                        },
                    ),
                )
            })
            .children(content)
            .when(panel_is_closed, |this| {
                this.child(
                    icon_button("open-panel", icons::OPEN_PANEL, "Open side panel", cx).on_click(
                        move |_, _, cx| {
                            opener.update(cx, |shown, cx| shown.set_panel(true, cx));
                        },
                    ),
                )
            });
        TitleBar::new()
            .window_controls(has_controls)
            .h(HEADER)
            .pl(if is_narrow { px(12.) } else { px(24.) })
            .pr(px(10.))
            .border_b_0()
            .bg(palette(cx).background)
            .child(div().relative().flex_1().h_full().child(bar))
    }

    fn agent_header(&self, agent: AgentId, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let swarm = self.swarm.read(cx);
        let Some(name) = swarm.book().agent(agent).map(|agent| agent.name.clone()) else {
            return vec![title("Deleted agent", px(16.), cx).into_any_element()];
        };

        let round = self.shown.read(cx).round;
        let round = round.filter(|_| !needs_you(agent, swarm, cx));
        if let Some(round) = round {
            let shown = self.shown.clone();
            let back = icon_button("back", icons::BACK, "Back to all rounds", cx).on_click(
                move |_, _, cx| {
                    shown.update(cx, |shown, cx| shown.go(Page::Agent(agent), cx));
                },
            );
            let chat = swarm.book().agent(agent).map(|agent| agent.chat);
            let more = icon_button("more", icons::MORE, "More for this round", cx)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    menu.when_some(chat, |menu, chat| {
                        menu.item(
                            PopupMenuItem::new("Open the whole conversation in Chats")
                                .on_click(move |_, window, cx| open_in_chats(chat, window, cx)),
                        )
                    })
                });
            return vec![
                div().ml(px(-8.)).child(back).into_any_element(),
                title(round_title(agent, round, swarm), px(16.), cx)
                    .flex_1()
                    .into_any_element(),
                more.into_any_element(),
            ];
        }

        let is_archived = swarm.book().agent(agent).is_some_and(Agent::is_archived);
        let (acts, shown) = (self.swarm.clone(), self.shown.clone());
        let more = icon_button("more", icons::MORE, format!("More for {name}"), cx)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
                agent_menu(menu, agent, &acts, &shown, window, cx)
            });
        let is_slow = swarm.is_slow(|action| is_about(action, agent));
        let saving = is_slow.then(|| Spinner::new().into_any_element());
        let mut header = vec![
            picture_of(agent, px(26.), swarm, cx).into_any_element(),
            title(name, px(16.), cx).flex_1().into_any_element(),
        ];
        header.extend(saving);
        if is_archived {
            let acts = self.swarm.clone();
            let restore = quiet_button("restore", "Restore", cx)
                .icon(icon(rows::RESTORE))
                .on_click(move |_, _, cx| {
                    acts.update(cx, |swarm, cx| swarm.act(Action::Restore { agent }, cx));
                });
            header.push(restore.into_any_element());
        }

        header.push(more.into_any_element());
        header
    }

    fn page(&self, page: Page, room: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let is_narrow = room < NARROW;
        match page {
            Page::Map => live_map(&self.swarm, &self.shown, room, cx).into_any_element(),
            Page::History => {
                let history = self.history.clone();
                history.update(cx, |history, cx| history.page(room, cx).into_any_element())
            }
            Page::Talks => all_talks(&self.swarm, &self.shown, cx).into_any_element(),
            Page::Usage => usage(&self.swarm, &self.shown, is_narrow, cx).into_any_element(),
            Page::Groups => groups(&self.swarm, is_narrow, cx).into_any_element(),
            Page::Talk(_) => self.talk.clone().into_any_element(),
            Page::Agent(agent) if self.chat_of(agent, cx).is_some() => {
                self.chat.clone().into_any_element()
            }
            Page::Agent(agent) => div()
                .v_flex()
                .size_full()
                .child(rounds(agent, &self.swarm, &self.shown, cx))
                .into_any_element(),
        }
    }

    fn side(&self, page: Page, cx: &mut Context<Self>) -> Option<(Pixels, AnyElement)> {
        match page {
            Page::Agent(agent) => {
                self.swarm.read(cx).book().agent(agent)?;
                Some((panel::WIDTH, self.panel.clone().into_any_element()))
            }
            Page::Map => {
                self.shown.read(cx).picked?;
                Some((panel::WIDTH, self.panel.clone().into_any_element()))
            }
            Page::Talk(talk) => {
                let members = members(talk, &self.swarm, &self.shown, cx)?;
                Some((talk::PANEL_WIDTH, members.into_any_element()))
            }
            Page::History => {
                let history = self.history.clone();
                let panel = history.update(cx, |history, cx| history.panel(cx).into_any_element());
                Some((panel::WIDTH, panel))
            }
            Page::Talks | Page::Usage | Page::Groups => None,
        }
    }

    /// What keeps the page from working, with the way out of it.
    fn trouble(&self, page: Page, cx: &mut Context<Self>) -> Option<Div> {
        let shows_chat = matches!(page, Page::Agent(agent) if self.chat_of(agent, cx).is_some());
        let chats = self.chats.read(cx);
        let swarm = self.swarm.read(cx);
        let lost = match chats.link() {
            Link::Lost(lost) => Some(lost),
            Link::Connecting => return None,
            Link::Connected => chats.other_server(),
        };
        let (reason, remedy) = match lost {
            Some(_) if shows_chat => return None,
            Some(lost) => (lost.reason.clone(), lost.remedy),
            None => (self.out_of_reach(swarm)?, None),
        };
        let needs_a_network = swarm.reach() == Some(Reach::NoNetwork) && remedy.is_none();
        let remedy = remedy.map(|remedy| {
            let label = match remedy {
                Remedy::Start => "Start Runtime",
                Remedy::Restart => "Restart Runtime",
            };
            main_button("bring-back-runtime", label, cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.chats
                        .update(cx, |chats, cx| chats.bring_back_runtime(remedy, cx));
                },
            ))
        });
        let settings = needs_a_network.then(|| {
            main_button("open-settings", "Open Runtime settings", cx).on_click(cx.listener(
                |this, _, window, cx| {
                    this.chat
                        .update(cx, |chat, cx| chat.open_settings("network", window, cx));
                },
            ))
        });
        Some(
            div()
                .h_flex()
                .flex_none()
                .flex_wrap()
                .gap_3()
                .mx_3()
                .mb_3()
                .p_3()
                .rounded(px(14.))
                .bg(palette(cx).raised)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.))
                        .child(problem("trouble", reason, cx)),
                )
                .children(remedy)
                .children(settings),
        )
    }

    fn out_of_reach(&self, swarm: &Swarm) -> Option<String> {
        if let Some(reason) = swarm.unreachable() {
            return Some(format!("Swarm cannot be reached. {reason}"));
        }

        match swarm.reach()? {
            Reach::Store => None,
            Reach::OutOfReach => Some(
                "Too few of your machines can be reached, so nothing can be changed. Here is what \
                 was last known."
                    .to_owned(),
            ),
            Reach::NoNetwork => Some(
                "Agents need a network of machines. Create one in the settings of Runtime, also \
                 if this is your only machine."
                    .to_owned(),
            ),
        }
    }

    /// The page before there is an agent.
    fn first_start(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let (swarm, shown) = (self.swarm.clone(), self.shown.clone());
        div()
            .v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(14.))
            .px_6()
            .child(icon(icons::SWARM).size(px(40.)).text_color(colours.accent))
            .child(title("Give an agent a duty", px(20.), cx))
            .child(
                div()
                    .max_w(px(400.))
                    .text_center()
                    .text_color(colours.soft)
                    .child("It works in rounds on its own, and asks you when it needs an answer."),
            )
            .child(
                main_button("first-agent", "New agent", cx).on_click(move |_, window, cx| {
                    DutyForm::open_new(swarm.clone(), shown.clone(), window, cx);
                }),
            )
    }
}

fn is_about(action: &Action, agent: AgentId) -> bool {
    match action {
        Action::Start(start) | Action::Import(start) => start.agent == agent,
        Action::ChangeDuty { agent: of, .. }
        | Action::ChangeInstructions { agent: of, .. }
        | Action::Pause { agent: of }
        | Action::Resume { agent: of }
        | Action::RunNow { agent: of, .. }
        | Action::Stop { agent: of }
        | Action::Archive { agent: of }
        | Action::Restore { agent: of } => *of == agent,
        Action::UndoArchive { agents } => agents.contains(&agent),
        Action::PauseEveryAgent => true,
        _ => false,
    }
}

/// Leaves the same margin on both sides of a narrow window.
fn fit_notifications(window: &Window, cx: &mut App) {
    let settings = NotificationSettings::default();
    let margins = settings.margins.left + settings.margins.right;
    let room = window.viewport_size().width - margins;
    Theme::global_mut(cx).notification.width = settings.width.min(room);
}

fn refusal_title(action: &Action) -> &'static str {
    match action {
        Action::Start(_) => "The agent was not started",
        Action::Import(_) => "The agent was not imported",
        Action::ChangeDuty { .. } => "The duty was not changed",
        Action::ChangeInstructions { .. } => "The instructions were not saved",
        Action::Pause { .. } | Action::PauseEveryAgent => "Not paused",
        Action::Resume { .. } => "The agent was not resumed",
        Action::RunNow { .. } => "No round was started",
        Action::Stop { .. } => "The agent was not stopped",
        Action::Archive { .. } => "The agent was not archived",
        Action::UndoArchive { .. } => "The agents were not brought back",
        Action::Restore { .. } => "The agent was not restored",
        Action::Delete { .. } => "The agent was not deleted",
        Action::Say(_) => "The message was not sent",
        Action::BringIn { .. } => "The agent was not brought in",
        Action::EndTalk { .. } => "The talk was not ended",
        Action::DeleteTalk { .. } => "The talk was not deleted",
        Action::ChangeLimits(_) => "The limit was not changed",
        Action::ChangeGroup { .. } => "The group was not changed",
        Action::Report(_)
        | Action::WakeMe(_)
        | Action::CancelWakeUp { .. }
        | Action::Watch { .. }
        | Action::Unwatch { .. } => "It was not done",
    }
}

impl Render for SwarmWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = window.viewport_size().width;
        let is_narrow = width < NARROW;
        let shown = self.shown.read(cx);
        let page = shown.page;
        let list_only = is_narrow && shown.list_in_front;
        let wants_panel = shown.panel.unwrap_or(width >= WIDE);
        let side = self.side(page, cx);
        let has_side = side.is_some();
        let side = side.filter(|_| wants_panel);
        let side_only = side.is_some() && width < WIDE;
        let list_width = if is_narrow { px(0.) } else { sidebar::WIDTH };
        let side_width = side.as_ref().map_or(px(0.), |(width, _)| *width);
        let room = if side_only {
            width - list_width
        } else {
            width - list_width - side_width
        };

        let swarm = self.swarm.read(cx);
        let is_bare = match page {
            Page::Map => swarm.book().active().next().is_none(),
            Page::Agent(_) => swarm.book().agents.is_empty(),
            _ => false,
        };
        let is_first_start = swarm.has_arrived() && swarm.reach() == Some(Reach::Store) && is_bare;
        let main = (!list_only && !side_only).then(|| {
            let header = self.header(
                page,
                is_narrow,
                side.is_none(),
                has_side && side.is_none(),
                cx,
            );
            let trouble = self.trouble(page, cx);
            let content = if is_first_start {
                self.first_start(cx).into_any_element()
            } else {
                self.page(page, room, cx)
            };
            div()
                .id("page")
                .role(Role::Main)
                .v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(header)
                .children(trouble)
                .child(div().flex_1().min_h_0().child(content))
        });
        let side = side.filter(|_| !list_only).map(|(width, panel)| {
            div()
                .id("side-panel")
                .test_support()
                .role(Role::Complementary)
                .aria_label("Side panel")
                .h_full()
                .bg(palette(cx).side)
                .map(|this| {
                    if side_only {
                        this.flex_1().min_w_0()
                    } else {
                        this.w(width).flex_none()
                    }
                })
                .child(panel)
        });
        div()
            .flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_size(text(TEXT, cx))
            .line_height(relative(1.5))
            .when(!is_narrow || list_only, |this| {
                this.child(sidebar(&self.swarm, &self.shown, list_only, cx))
            })
            .children(main)
            .children(side)
    }
}
