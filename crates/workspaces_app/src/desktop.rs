//! The Desktop part of the side panel, and the same desktop as a whole page.

use gpui_kit::{
    component::{ActiveTheme, Sizable, StyledExt, button::Button, spinner::Spinner},
    prelude::FluentBuilder,
    *,
};
use runtime_client::desktop::{Desktop as Stream, Update};
use runtime_protocol::{
    desktop::{Command, Frame, Input, Request, State},
    id::ChatId,
};
use tokio::sync::{mpsc, watch};
use ui_appearance::{busy, palette};
use ui_chat::touch;

use crate::{
    changes::back_button,
    controls::{icon_button, main_button, row, text},
    git_panel::waiting,
    header::FITS_DETAILS,
    icons::{self, icon},
    menu::{Menu, MenuButton},
    reach::Reach,
    screen::{Picture, Screen},
    servers::TRY_AGAIN,
    widgets::{entry, one_line, title, title_bar},
    window::WorkspacesWindow,
};

/// Around the picture, in both themes.
pub const SURROUND: u32 = 0x000a_0b0d;
const WIDEST: Pixels = px(1080.);
const NOT_CONNECTED: &str = "The desktop is not connected. Try again when it is";

/// What the window has to do about it.
pub enum Wish {
    Expand,
    /// What the person asked for was not done.
    Refused(Command, SharedString),
}

pub struct Desktop {
    reach: Reach,
    chat: ChatId,
    pub screen: Entity<Screen>,
    stream: Option<Open>,
    is_watched: bool,
    /// What Runtime said last, and whether this window has control.
    known: Option<(State, bool)>,
    /// Shown as done until Runtime says what came of it.
    asked: Option<Command>,
    /// The agent was at it before a person took over.
    is_agents: bool,
    /// The stream ended, and has not said anything again yet.
    is_lost: bool,
    /// Why there is no stream.
    refused: Option<SharedString>,
    /// Why it did not start.
    problem: Option<SharedString>,
}

struct Open {
    requests: mpsc::UnboundedSender<Request>,
    _reading: [Task<()>; 2],
}

/// What stands in the place of the picture.
struct Notice {
    sign: AnyElement,
    title: SharedString,
    detail: Option<AnyElement>,
    action: Option<Button>,
}

impl EventEmitter<Wish> for Desktop {}

impl Desktop {
    pub fn new(reach: Reach, chat: ChatId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let screen = cx.new(|cx| Screen::new(window, cx));
        cx.subscribe(&screen, |this, _, input: &Input, _| {
            if let Some(stream) = &this.stream {
                let _ = stream.requests.send(Request::Input(*input));
            }
        })
        .detach();
        cx.observe(&reach.chats, |this, _, cx| this.sync(cx))
            .detach();
        Self {
            reach,
            chat,
            screen,
            stream: None,
            is_watched: false,
            known: None,
            asked: None,
            is_agents: false,
            is_lost: false,
            refused: None,
            problem: None,
        }
    }

    /// Nothing is read while nobody looks, unless the person has control: the end of
    /// the stream would hand it back.
    pub fn watch(&mut self, is_watched: bool, cx: &mut Context<Self>) {
        self.is_watched = is_watched;
        if is_watched && self.stream.is_none() {
            self.open(cx);
        }

        self.close_unwatched();
    }

    fn close_unwatched(&mut self) {
        let has_control = matches!(self.shown(), Some((_, true)));
        if !self.is_watched && !has_control {
            self.stream = None;
            self.asked = None;
        }
    }

    pub fn open(&mut self, cx: &mut Context<Self>) {
        self.refused = None;
        let Stream {
            requests,
            updates,
            frames,
        } = self.reach.chats.read(cx).connection().desktop(self.chat);
        let _reading = [self.read_updates(updates, cx), self.read_frames(frames, cx)];
        self.stream = Some(Open { requests, _reading });
        cx.notify();
    }

    fn read_updates(
        &self,
        mut updates: mpsc::UnboundedReceiver<Update>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while let Some(update) = updates.recv().await {
                let taken = this.update(cx, |this, cx| this.take_in(update, cx));
                if taken.is_err() {
                    return;
                }
            }

            let _ = this.update(cx, Self::lose);
        })
    }

    /// Only the newest frame is made ready, so a slow window skips the others.
    fn read_frames(
        &self,
        mut frames: watch::Receiver<Option<Frame>>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while frames.changed().await.is_ok() {
                let Some(frame) = frames.borrow_and_update().clone() else {
                    continue;
                };
                let ready = cx.background_spawn(async move { Picture::new(&frame) });
                let Some(picture) = ready.await else {
                    log::warn!("A frame of a desktop has the wrong size");
                    continue;
                };
                let shown = this.update(cx, |this, cx| {
                    this.screen
                        .update(cx, |screen, cx| screen.show(picture, cx));
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
            }
        })
    }

    fn take_in(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::State { state, has_control } => {
                self.is_lost = false;
                self.asked = None;
                match state {
                    State::Idle => self.is_agents = false,
                    State::Agent => self.is_agents = true,
                    _ => {}
                }

                if !has_picture(&state) {
                    self.screen.update(cx, Screen::clear);
                }

                if state != State::Stopped {
                    self.problem = None;
                }

                self.known = Some((state, has_control));
                self.close_unwatched();
            }
            Update::Error(message) => {
                let message = SharedString::from(message);
                if let Some(command) = self.asked.take() {
                    cx.emit(Wish::Refused(command, message));
                } else if self.is_down() {
                    self.problem = Some(message);
                }
            }
            Update::Refused(error) => {
                if !self.is_offline(cx) {
                    self.refused = Some(error.message.into());
                }
            }
        }

        self.sync(cx);
    }

    /// It is not running, or not yet.
    fn is_down(&self) -> bool {
        let known = self.known.as_ref().map(|(state, _)| state);
        matches!(known, Some(State::None | State::Starting | State::Stopped))
    }

    fn lose(&mut self, cx: &mut Context<Self>) {
        self.stream = None;
        if let Some(command) = self.asked.take() {
            cx.emit(Wish::Refused(command, NOT_CONNECTED.into()));
        }

        if let Some((_, has_control)) = &mut self.known {
            *has_control = false;
        }

        self.is_lost = self.refused.is_none();
        self.sync(cx);
        if !self.is_lost {
            return;
        }

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TRY_AGAIN).await;
            let _ = this.update(cx, |this, cx| {
                if this.is_watched && this.is_lost && this.stream.is_none() {
                    this.open(cx);
                }
            });
        })
        .detach();
    }

    /// Shows a request as done, and has Runtime do it. Says whether it could be asked.
    pub fn ask(&mut self, command: Command, cx: &mut Context<Self>) -> bool {
        let Some(stream) = &self.stream else {
            cx.emit(Wish::Refused(command, NOT_CONNECTED.into()));
            return false;
        };

        let is_sent = stream.requests.send(Request::Command(command)).is_ok();
        self.asked = is_sent.then_some(command);
        self.sync(cx);
        is_sent
    }

    /// What the person sees, with what they asked for already done.
    /// Whether the person uses it, so that a finger on it is for it.
    pub fn is_in_use(&self) -> bool {
        matches!(self.shown(), Some((_, true)))
    }

    fn shown(&self) -> Option<(State, bool)> {
        let (state, has_control) = self.known.clone()?;
        let free = if self.is_agents {
            State::Agent
        } else {
            State::Idle
        };
        Some(match self.asked {
            Some(Command::Start | Command::Restart) => (State::Starting, false),
            Some(Command::Stop) => (State::None, false),
            Some(Command::TakeOver) => (State::TakenOver, true),
            Some(Command::HandBack) => (free, false),
            Some(Command::CheckAgain) | None => (state, has_control),
        })
    }

    /// The picture follows who has control.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let is_asked = self.asked.is_some();
        let has_control = matches!(self.known, Some((State::TakenOver, true))) && !is_asked;
        let is_out_of_reach = self.is_out_of_reach(cx);
        self.screen.update(cx, |screen, cx| {
            screen.set_control(has_control, cx);
            screen.set_out_of_reach(is_out_of_reach, cx);
        });
        cx.notify();
    }

    fn is_offline(&self, cx: &App) -> bool {
        let on = self.reach.machine(self.chat, cx);
        let mut machines = self.reach.chats.read(cx).machines().iter();
        let machine = machines.find(|known| Some(&known.machine) == on.as_ref());
        machine.is_some_and(|machine| !machine.is_online)
    }

    fn is_out_of_reach(&self, cx: &App) -> bool {
        let is_here = self.reach.is_here(self.chat, cx);
        self.is_offline(cx) || self.is_lost && !is_here
    }

    fn machine_name(&self, cx: &App) -> Option<String> {
        let on = self.reach.machine(self.chat, cx)?;
        let name = self.reach.chats.read(cx).machine_name(&on)?;
        Some(name.to_owned())
    }

    fn agent_name(&self, cx: &App) -> String {
        let chats = self.reach.chats.read(cx);
        let agent = chats.summary(self.chat).and_then(|chat| chat.agent.clone());
        agent.map_or_else(
            || "The agent".to_owned(),
            |agent| chats.harness_name(&agent),
        )
    }

    /// `None` while there is a picture to look at.
    fn notice(&self, cx: &mut Context<Self>) -> Option<Notice> {
        let colours = *palette(cx);
        let sign = |picture: &[u8], colour: Hsla| {
            let picture = icon(picture).size(px(26.)).text_color(colour);
            picture.into_any_element()
        };
        let warning = || sign(icons::NEEDS_INPUT, colours.warning);
        let desktop = || sign(icons::DESKTOP, colours.muted);
        let ask = |id: &'static str, name: &'static str, command: Command| {
            main_button(id, name, cx).on_click(cx.listener(move |this, _, _, cx| {
                this.ask(command, cx);
            }))
        };
        let name = self.machine_name(cx);
        let machine = name.clone().unwrap_or_else(|| "This machine".to_owned());
        let has_picture = self.screen.read(cx).has_picture();
        if self.is_out_of_reach(cx) {
            return (!has_picture).then(|| Notice {
                sign: warning(),
                title: format!("{machine} is out of reach").into(),
                detail: None,
                action: None,
            });
        }

        if let Some(refused) = self.refused.clone() {
            let again = main_button("open-desktop-again", "Try again", cx)
                .on_click(cx.listener(|this, _, _, cx| this.open(cx)));
            return Some(Notice {
                sign: warning(),
                title: "The desktop did not open".into(),
                detail: Some(self.detail(refused, cx)),
                action: Some(again),
            });
        }

        let problem = self.problem.clone();
        let problem = problem.map(|problem| self.detail(problem, cx));
        let (state, _) = self.shown()?;
        Some(match state {
            State::Idle | State::Agent | State::TakenOver => return None,
            State::Off => {
                let machine = name.unwrap_or_else(|| "this machine".to_owned());
                let open = main_button("open-settings", "Open Runtime settings", cx)
                    .icon(icon(icons::RUNTIME))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.reach.view.update(cx, |view, cx| {
                            view.open_settings("network", window, cx);
                        });
                    }));
                Notice {
                    sign: desktop(),
                    title: format!("VNC is off on {machine}").into(),
                    detail: None,
                    action: (!touch::is_on(cx)).then_some(open),
                }
            }
            State::Missing(programs) => {
                let programs = programs.into_iter().map(|program| {
                    div()
                        .px(px(12.))
                        .py(px(7.))
                        .rounded(px(7.))
                        .bg(colours.code)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(text(px(12.5), cx))
                        .child(program)
                });
                let programs = div()
                    .v_flex()
                    .w(px(240.))
                    .gap(px(6.))
                    .children(programs.collect::<Vec<_>>());
                let is_checking = self.asked == Some(Command::CheckAgain);
                let check = ask("check-desktop", "Check again", Command::CheckAgain);
                Notice {
                    sign: warning(),
                    title: format!("{machine} needs these programs for a desktop").into(),
                    detail: Some(programs.into_any_element()),
                    action: Some(busy(check, is_checking)),
                }
            }
            State::None => Notice {
                sign: desktop(),
                title: "No desktop yet".into(),
                detail: problem,
                action: Some(ask("start-desktop", "Start desktop", Command::Start)),
            },
            State::Starting => Notice {
                sign: Spinner::new()
                    .with_size(px(26.))
                    .color(colours.soft)
                    .into_any_element(),
                title: "Starting the desktop".into(),
                detail: None,
                action: None,
            },
            State::Stopped => Notice {
                sign: warning(),
                title: "The desktop stopped".into(),
                detail: problem,
                action: Some(ask("start-desktop", "Start again", Command::Start)),
            },
        })
    }

    fn detail(&self, message: SharedString, cx: &App) -> AnyElement {
        div()
            .id("desktop-problem")
            .test_support()
            .role(Role::Label)
            .aria_label(message.clone())
            .max_w(px(340.))
            .text_center()
            .text_size(text(px(13.), cx))
            .text_color(palette(cx).muted)
            .child(message)
            .into_any_element()
    }

    /// Who is at the desktop, unless that says nothing new to the person.
    fn use_line(&self, cx: &App) -> (Option<AnyElement>, String) {
        if self.is_out_of_reach(cx) {
            let machine = self.machine_name(cx);
            let machine = machine.unwrap_or_else(|| "The machine".to_owned());
            let sign = icon(icons::NEEDS_INPUT)
                .size(px(15.))
                .flex_none()
                .text_color(palette(cx).warning);
            return (
                Some(sign.into_any_element()),
                format!("{machine} is out of reach"),
            );
        }

        match self.shown() {
            Some((State::Agent, _)) => {
                let sign = Spinner::new().small().into_any_element();
                (Some(sign), format!("{} is using it", self.agent_name(cx)))
            }
            Some((State::TakenOver, true)) => {
                (None, "The agent waits until you hand back".to_owned())
            }
            Some((State::TakenOver, false)) => {
                (None, "View only. Another window has control.".to_owned())
            }
            _ => (None, "Not in use".to_owned()),
        }
    }

    fn said(&self, cx: &App) -> impl IntoElement + use<> {
        let (sign, words) = self.use_line(cx);
        div()
            .id("desktop-use")
            .test_support()
            .role(Role::Status)
            .aria_label(words.clone())
            .h_flex()
            .min_w_0()
            .gap(px(8.))
            .children(sign)
            .child(one_line(words))
    }

    /// Restart and Stop, unless another window has control.
    fn more(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let is_others = matches!(self.shown(), Some((State::TakenOver, false)));
        if is_others || self.is_out_of_reach(cx) {
            return None;
        }

        let this = cx.entity();
        let menu = move |menu: Menu, _: &App| {
            let act = |command: Command| {
                let this = this.clone();
                move |_: &mut Window, cx: &mut App| {
                    this.update(cx, |this, cx| {
                        this.ask(command, cx);
                    });
                }
            };
            let restart = entry("Restart desktop", icons::RESTART, act(Command::Restart));
            let stop = entry("Stop desktop", icons::STOP, act(Command::Stop));
            menu.least_width(px(200.)).choice(restart).choice(stop)
        };
        let label = "More for this desktop";
        let button = icon_button("desktop-menu", icons::MORE, label, cx);
        let button = MenuButton::new(button, label, Anchor::TopRight, menu);
        Some(button.into_any_element())
    }

    /// Take over, or hand back. `None` while the person can do neither.
    fn control(&self, cx: &mut Context<Self>) -> Option<Button> {
        if self.is_out_of_reach(cx) || !self.screen.read(cx).has_picture() {
            return None;
        }

        let hand = icon(icons::TAKE_OVER);
        match self.shown()? {
            (State::Idle | State::Agent, _) => {
                let button = main_button("take-over", "Take over", cx).icon(hand);
                Some(button.on_click(cx.listener(|this, _, _, cx| {
                    if this.ask(Command::TakeOver, cx) {
                        cx.emit(Wish::Expand);
                    }
                })))
            }
            (State::TakenOver, true) => {
                let button = main_button("hand-back", "Hand back", cx).icon(hand);
                Some(button.on_click(cx.listener(|this, _, _, cx| {
                    this.ask(Command::HandBack, cx);
                })))
            }
            _ => None,
        }
    }

    fn picture(&self, cx: &App) -> Div {
        let is_waiting = !self.screen.read(cx).has_picture();
        div()
            .relative()
            .child(self.screen.clone())
            .when(is_waiting, |this| {
                this.child(waiting().absolute().size_full())
            })
    }
}

fn has_picture(state: &State) -> bool {
    matches!(state, State::Idle | State::Agent | State::TakenOver)
}

impl Notice {
    fn draw(self, cx: &App) -> Div {
        div()
            .v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(14.))
            .px(px(24.))
            .pt(px(24.))
            .pb(px(90.))
            .child(self.sign)
            .child(
                div()
                    .id("desktop-state")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(self.title.clone())
                    .text_center()
                    .text_size(text(px(14.), cx))
                    .font_semibold()
                    .child(self.title),
            )
            .children(self.detail)
            .children(self.action)
    }
}

impl Render for Desktop {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(notice) = self.notice(cx) {
            return notice.draw(cx);
        }

        if self.known.is_none() {
            return waiting().size_full();
        }

        let is_out_of_reach = self.is_out_of_reach(cx);
        let is_touch = touch::is_on(cx);
        let expand = (!is_out_of_reach && !is_touch).then(|| {
            icon_button("expand-desktop", icons::EXPAND, "Expand the desktop", cx)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(Wish::Expand)))
        });
        let bar = div()
            .h_flex()
            .flex_none()
            .min_h(row(px(38.), cx))
            .gap(px(8.))
            .pl(px(if is_touch { 16. } else { 14. }))
            .pr(px(if is_touch { 4. } else { 10. }))
            .pb(px(if is_touch { 0. } else { 8. }))
            .text_size(text(px(13.), cx))
            .child(self.said(cx))
            .child(div().flex_1())
            .children(expand)
            .children(self.more(cx));
        let shape = self.screen.read(cx).shape();
        if is_touch {
            let picture = div()
                .rounded(px(14.))
                .overflow_hidden()
                .bg(rgb(SURROUND))
                .child(self.picture(cx).w_full().aspect_ratio(shape));
            return div()
                .v_flex()
                .size_full()
                .min_h_0()
                .child(div().flex_none().p(px(12.)).child(picture))
                .child(bar)
                .child(div().flex_1())
                .children(
                    self.control(cx)
                        .map(|button| div().flex().flex_none().p(px(12.)).child(button.flex_1())),
                );
        }

        let picture = div()
            .flex_none()
            .p(px(12.))
            .bg(rgb(SURROUND))
            .child(self.picture(cx).w_full().aspect_ratio(shape));
        let control = self.control(cx).map(|button| {
            div()
                .flex()
                .flex_none()
                .justify_end()
                .p(px(12.))
                .child(button)
        });
        div()
            .v_flex()
            .size_full()
            .min_h_0()
            .child(bar)
            .child(picture)
            .children(control)
    }
}

impl WorkspacesWindow {
    /// The desktop in place of the chat.
    pub(crate) fn desktop_page(
        &self,
        desktop: &Entity<Desktop>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fits = window.viewport_size().width >= FITS_DETAILS;
        let entry = self.entry(desktop.read(cx).chat, cx);
        let details = entry.filter(|_| fits);
        let details = details.map(|entry| self.details(&entry, cx));
        let (notice, said, control, more) = desktop.update(cx, |desktop, cx| {
            let notice = desktop.notice(cx).map(|notice| notice.draw(cx));
            let has_picture = notice.is_none() && desktop.known.is_some();
            let said = (fits && has_picture).then(|| desktop.said(cx));
            let control = desktop.control(cx).filter(|_| has_picture);
            let more = desktop.more(cx).filter(|_| has_picture);
            (notice, said, control, more)
        });
        let colours = *palette(cx);
        let head = div()
            .h_flex()
            .w_full()
            .min_w_0()
            .gap(px(10.))
            .child(back_button(cx).on_click(cx.listener(|this, _, _, cx| {
                this.main = None;
                cx.notify();
            })))
            .child(title("Desktop", px(16.), cx).flex_shrink_1())
            .children(details)
            .child(div().flex_1())
            .children(said.map(|said| {
                div()
                    .min_w_0()
                    .text_size(text(px(13.5), cx))
                    .text_color(colours.muted)
                    .child(said)
            }))
            .children(control)
            .children(more);
        let is_notice = notice.is_some();
        let body = match notice {
            Some(notice) => notice,
            None => div()
                .h_flex()
                .size_full()
                .justify_center()
                .p(px(18.))
                .child(desktop.read(cx).picture(cx).size_full().max_w(WIDEST)),
        };
        div()
            .v_flex()
            .size_full()
            .child(title_bar(head, px(14.), colours.side, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .when(!is_notice, |this| this.bg(rgb(SURROUND)))
                    .child(body),
            )
            .into_any_element()
    }
}
