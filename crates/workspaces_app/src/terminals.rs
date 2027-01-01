//! The Terminal part of the side panel: the terminals of one chat, under its sandbox.

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use gpui_kit::{component::StyledExt, prelude::FluentBuilder, *};
use runtime_protocol::id::ChatId;
use ui_appearance::{filled_button, palette, problem};
use ui_chat::touch;
use workspaces_protocol::message::{Reply, Request, Size, TerminalId};

use crate::{
    controls::{icon_button, quiet_button, row, text},
    git_panel::waiting,
    icons::{self, icon},
    reach::Reach,
    servers::{ODD_ANSWER, On, Said},
    terminal::{Sent, Terminal},
    widgets::SEGMENT,
};

pub struct Terminals {
    reach: Reach,
    chat: ChatId,
    list: Vec<Tab>,
    shown: usize,
    /// How many were opened, for their names.
    count: usize,
    /// What was written to terminals whose number is not known yet.
    early: Vec<(On, TerminalId, String)>,
}

struct Tab {
    number: usize,
    name: SharedString,
    on: On,
    state: State,
    terminal: Entity<Terminal>,
}

enum State {
    Opening,
    Open(TerminalId),
    /// It cannot be used any more, or never could.
    Failed(String),
}

impl Terminals {
    pub fn new(reach: Reach, chat: ChatId, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&reach.servers, |this, _, said: &Said, cx| match said {
            Said::Output {
                on,
                terminal,
                bytes,
            } => this.write(on, *terminal, bytes, cx),
            Said::TerminalEnded { on, terminal } => this.ended(on, *terminal, cx),
            Said::Lost(on) => this.lost(on, cx),
            Said::FolderChanged(_) => {}
        })
        .detach();
        Self {
            reach,
            chat,
            list: Vec::new(),
            shown: 0,
            count: 0,
            early: Vec::new(),
        }
    }

    /// Opens the first terminal, once the person looks here.
    pub fn show(&mut self, cx: &mut Context<Self>) {
        if self.list.is_empty() {
            self.open(cx);
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.list.get(self.shown) {
            tab.terminal
                .update(cx, |terminal, cx| terminal.focus(window, cx));
        }
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        self.count += 1;
        let number = self.count;
        let name: SharedString = format!("Terminal {number}").into();
        let terminal = cx.new(|cx| Terminal::new(name.clone(), cx));
        cx.subscribe(&terminal, move |this, _, sent: &Sent, cx| {
            this.send(number, sent, cx);
        })
        .detach();
        self.list.push(Tab {
            number,
            name,
            on: self.reach.machine(self.chat, cx),
            state: State::Opening,
            terminal,
        });
        self.shown = self.list.len() - 1;
        self.start(number, cx);
    }

    fn start(&mut self, number: usize, cx: &mut Context<Self>) {
        let on = self.reach.machine(self.chat, cx);
        let Some(tab) = self.tab(number) else {
            return;
        };
        tab.state = State::Opening;
        tab.on = on;
        let asked = tab.terminal.read(cx).room();
        let request = Request::OpenTerminal {
            chat: self.chat,
            size: asked,
        };
        let answer = self.reach.ask(self.chat, request, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                match answer {
                    Ok(Reply::Terminal(id)) => this.opened(number, id, asked, cx),
                    Ok(_) => this.fail(number, ODD_ANSWER.to_owned()),
                    Err(message) => this.fail(number, message),
                }

                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn opened(&mut self, number: usize, id: TerminalId, asked: Size, cx: &mut Context<Self>) {
        let Some(tab) = self.tab(number) else {
            let request = Request::CloseTerminal { terminal: id };
            drop(self.reach.ask(self.chat, request, cx));
            return;
        };

        tab.state = State::Open(id);
        let (on, terminal) = (tab.on.clone(), tab.terminal.clone());
        let room = terminal.read(cx).room();
        if room != asked {
            self.send(number, &Sent::Resized(room), cx);
        }

        let early = std::mem::take(&mut self.early);
        for (from, terminal, bytes) in early {
            if terminal == id && from == on {
                self.write(&from, terminal, &bytes, cx);
            } else {
                self.early.push((from, terminal, bytes));
            }
        }
    }

    fn fail(&mut self, number: usize, message: String) {
        if let Some(tab) = self.tab(number) {
            tab.state = State::Failed(message);
        }
    }

    fn tab(&mut self, number: usize) -> Option<&mut Tab> {
        self.list.iter_mut().find(|tab| tab.number == number)
    }

    fn find(&self, on: &On, id: TerminalId) -> Option<&Tab> {
        let mut tabs = self.list.iter();
        tabs.find(|tab| tab.on == *on && matches!(tab.state, State::Open(open) if open == id))
    }

    fn send(&mut self, number: usize, sent: &Sent, cx: &mut Context<Self>) {
        let Some(tab) = self.tab(number) else {
            return;
        };
        let State::Open(terminal) = tab.state else {
            return;
        };

        let request = match sent {
            Sent::Typed(bytes) => Request::Type {
                terminal,
                bytes: BASE64.encode(bytes),
            },
            Sent::Resized(size) => Request::Resize {
                terminal,
                size: *size,
            },
        };
        let on = tab.on.clone();
        self.ask(on, request, cx);
    }

    /// Nobody waits for the answer.
    fn ask(&self, on: On, request: Request, cx: &mut Context<Self>) {
        self.reach
            .servers
            .update(cx, |servers, cx| drop(servers.ask(on, request, cx)));
    }

    fn write(&mut self, on: &On, id: TerminalId, bytes: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.find(on, id) else {
            let mut tabs = self.list.iter();
            if tabs.any(|tab| tab.on == *on && matches!(tab.state, State::Opening)) {
                self.early.push((on.clone(), id, bytes.to_owned()));
            }

            return;
        };
        let bytes = match BASE64.decode(bytes) {
            Ok(bytes) => bytes,
            Err(error) => {
                log::warn!("What a terminal wrote cannot be read: {error}");
                return;
            }
        };

        tab.terminal
            .update(cx, |terminal, cx| terminal.write(&bytes, cx));
        let shown = Request::Shown {
            terminal: id,
            bytes: u64::try_from(bytes.len()).unwrap_or_default(),
        };
        self.ask(on.clone(), shown, cx);
    }

    /// Its shell has ended, as after `exit`.
    fn ended(&mut self, on: &On, id: TerminalId, cx: &mut Context<Self>) {
        if let Some(number) = self.find(on, id).map(|tab| tab.number) {
            self.remove(number);
            cx.notify();
        }
    }

    fn lost(&mut self, on: &On, cx: &mut Context<Self>) {
        for tab in &mut self.list {
            if tab.on == *on && matches!(tab.state, State::Open(_)) {
                let message = "The connection to the machine was lost, and the terminal ended";
                tab.state = State::Failed(message.to_owned());
            }
        }

        self.early.retain(|(from, _, _)| from != on);
        cx.notify();
    }

    fn close(&mut self, number: usize, cx: &mut Context<Self>) {
        let tab = self.tab(number);
        let open = tab.and_then(|tab| match tab.state {
            State::Open(terminal) => Some((tab.on.clone(), terminal)),
            State::Opening | State::Failed(_) => None,
        });
        if let Some((on, terminal)) = open {
            self.ask(on, Request::CloseTerminal { terminal }, cx);
        }

        self.remove(number);
        cx.notify();
    }

    fn remove(&mut self, number: usize) {
        let place = self.list.iter().position(|tab| tab.number == number);
        if let Some(place) = place {
            self.list.remove(place);
            if self.shown > place || self.shown == self.list.len() {
                self.shown = self.shown.saturating_sub(1);
            }
        }
    }

    /// The keys that a soft keyboard does not have.
    fn key_row(&self, terminal: &Entity<Terminal>, cx: &App) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let key = |name: &'static str, label: &'static str| {
            filled_button(
                ElementId::Name(format!("key-{name}").into()),
                colours.dialog_button,
                colours.dialog_button_hover,
                colours.text,
                cx,
            )
            .flex_1()
            .min_w_0()
            .h(SEGMENT)
            .px_0()
            .rounded(px(10.))
            .text_size(text(px(11.5), cx))
            .font_semibold()
            .accessibility_label(label)
        };
        let press = |name: &'static str| {
            let terminal = terminal.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                terminal.update(cx, |terminal, cx| terminal.press_named(name, cx));
            }
        };
        let held = terminal.read(cx).held();
        let modifier =
            |name: &'static str, label: &'static str, is_held: bool, other: Modifiers| {
                let terminal = terminal.clone();
                key(name, label)
                    .label(name)
                    .toggled(is_held)
                    .when(is_held, |key| {
                        key.bg(colours.selected).text_color(colours.accent)
                    })
                    .on_click(move |_, _, cx| {
                        terminal.update(cx, |terminal, cx| terminal.hold(other, cx));
                    })
            };
        let control = Modifiers {
            control: !held.control,
            ..held
        };
        let alt = Modifiers {
            alt: !held.alt,
            ..held
        };
        let arrows = [
            ("left", "Left", icons::LEFT),
            ("up", "Up", icons::UP),
            ("down", "Down", icons::DOWN),
            ("right", "Right", icons::RIGHT),
        ];
        let arrows = arrows.map(|(name, label, picture)| {
            key(name, label)
                .icon(icon(picture).size(px(18.)))
                .on_click(press(name))
        });
        div()
            .id("keys")
            .role(Role::Group)
            .aria_label("Keys")
            .h_flex()
            .flex_none()
            .gap(px(6.))
            .p(px(8.))
            .child(
                key("escape", "Escape")
                    .label("Esc")
                    .on_click(press("escape")),
            )
            .child(key("tab", "Tab").label("Tab").on_click(press("tab")))
            .child(modifier("Ctrl", "Control", held.control, control))
            .child(modifier("Alt", "Alt", held.alt, alt))
            .children(arrows)
    }

    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let is_touch = touch::is_on(cx);
        let tabs = self.list.iter().enumerate().map(|(place, tab)| {
            let is_shown = place == self.shown;
            let (colour, text_colour) = if is_shown {
                (colours.selected, colours.text)
            } else if is_touch {
                (colours.background, colours.muted)
            } else {
                (colours.side, colours.muted)
            };
            let number = tab.number;
            let close = is_shown.then(|| {
                let label = format!("Close {}", tab.name);
                icon_button(("close-terminal", number), icons::CLOSE, label, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.close(number, cx)))
            });
            let button = filled_button(
                ("terminal-tab", number),
                colour,
                colours.hover,
                text_colour,
                cx,
            )
            .h(row(px(30.), cx))
            .px(px(10.))
            .text_size(text(px(13.), cx))
            .label(tab.name.clone())
            .toggled(is_shown)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.shown = place;
                this.focus(window, cx);
                cx.notify();
            }));
            div().h_flex().flex_none().child(button).children(close)
        });
        let tabs: Vec<_> = tabs.collect();
        div()
            .id("terminals")
            .h_flex()
            .flex_none()
            .gap(px(2.))
            .px(px(8.))
            .pb(px(4.))
            .overflow_x_scroll()
            .children(tabs)
            .child(
                icon_button("new-terminal", icons::ADD, "New terminal", cx).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.open(cx);
                        this.focus(window, cx);
                    },
                )),
            )
    }
}

impl Render for Terminals {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.list.get(self.shown);
        let failed = tab.and_then(|tab| match &tab.state {
            State::Failed(message) => Some((tab.number, message.clone())),
            State::Opening | State::Open(_) => None,
        });
        let failed = failed.map(|(number, message)| {
            div()
                .v_flex()
                .flex_none()
                .items_start()
                .gap(px(10.))
                .px(px(16.))
                .py(px(10.))
                .child(problem("terminal", message, cx))
                .child(
                    quiet_button("open-terminal-again", "Try again", cx)
                        .on_click(cx.listener(move |this, _, _, cx| this.start(number, cx))),
                )
        });
        let is_opening = tab.is_some_and(|tab| matches!(tab.state, State::Opening));
        let screen = tab.map(|tab| tab.terminal.clone());
        let keys = screen.as_ref().filter(|_| touch::is_on(cx));
        let keys = keys.map(|terminal| self.key_row(terminal, cx));
        div()
            .v_flex()
            .size_full()
            .min_h_0()
            .child(self.tabs(cx))
            .children(failed)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .children(screen)
                    .when(is_opening, |this| {
                        this.child(waiting().absolute().size_full())
                    }),
            )
            .children(keys)
    }
}
