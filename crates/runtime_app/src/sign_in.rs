//! Signs in to an account on one machine, without a terminal.

use std::num::NonZero;

use gpui_kit::{
    component::{
        Disableable, StyledExt, WindowExt,
        button::{Button, ButtonVariants},
        clipboard::Clipboard,
        input::InputState,
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    account::{Login, SignInEvent, SignInPage},
    command::Command,
    mcp::Secret,
};

use ui_appearance::palette;

use crate::{
    icons::{self, icon},
    network::Network,
    theme,
    widgets::{
        DIALOG_WIDTH, dialog_button, dialog_footer, open_dialog_that_resizes, problem, text_field,
    },
};

const TERMINAL_ROWS: NonZero<u16> = NonZero::new(40).unwrap();
const TERMINAL_COLUMNS: NonZero<u16> = NonZero::new(120).unwrap();
const TERMINAL_PADDING: Pixels = px(12.);
/// The space that a dialog has on its left and right.
const DIALOG_PADDING: Pixels = px(16.);
/// What the window needs above and below the terminal.
const AROUND_TERMINAL: Pixels = px(240.);

pub struct SignIn {
    network: Entity<Network>,
    /// `None` once it has finished or was cancelled.
    login: Option<Login>,
    page: Option<SignInPage>,
    code: Entity<InputState>,
    code_error: Option<SharedString>,
    is_code_sent: bool,
    failure: Option<SharedString>,
    terminal: vt100::Parser,
    shows_terminal: bool,
    terminal_focus: FocusHandle,
    terminal_scroll: ScrollHandle,
    /// Where the terminal was last scrolled to, and its height then.
    scrolled_to: Option<(Pixels, Pixels)>,
}

impl SignIn {
    pub fn open(network: Entity<Network>, login: Login, window: &mut Window, cx: &mut App) {
        let title = {
            let network = network.read(cx);
            let machine = match &login.machine {
                Some(machine) => network.machine_name(machine),
                None => network.this_machine().map(|machine| machine.name.as_str()),
            };
            let machine = machine.unwrap_or("this computer");
            format!(
                "Sign in to {} on {machine}",
                network.harness_name(&login.harness)
            )
        };
        network.update(cx, |network, cx| {
            network.set_open_sign_in(Some(login.clone()), cx);
        });
        let view = cx.new(|cx| Self::new(network, login, window, cx));
        let sized = view.clone();
        let submit = view.clone();
        let closed = view.clone();
        open_dialog_that_resizes(
            title,
            move |cx| sized.read(cx).width(cx),
            view,
            move |window, cx| submit.update(cx, |this, cx| this.send_code(window, cx)),
            move |cx| {
                closed.update(cx, |this, cx| this.cancel(cx));
            },
            window,
            cx,
        );
    }

    fn new(
        network: Entity<Network>,
        login: Login,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.subscribe_in(
            &network,
            window,
            |this, _, event: &SignInEvent, window, cx| {
                this.handle(event.clone(), window, cx);
            },
        )
        .detach();
        let mut sign_in = Self {
            network,
            login: Some(login),
            page: None,
            code: cx.new(|cx| InputState::new(window, cx)),
            code_error: None,
            is_code_sent: false,
            failure: None,
            terminal: vt100::Parser::new(TERMINAL_ROWS, TERMINAL_COLUMNS, 0),
            shows_terminal: false,
            terminal_focus: cx.focus_handle(),
            terminal_scroll: ScrollHandle::new(),
            scrolled_to: None,
        };
        sign_in.start(cx);
        sign_in
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.page = None;
        self.code_error = None;
        self.is_code_sent = false;
        self.failure = None;
        self.terminal = vt100::Parser::new(TERMINAL_ROWS, TERMINAL_COLUMNS, 0);
        if let Some(login) = &self.login {
            self.send(Command::StartSignIn(login.clone()), cx);
        }

        cx.notify();
    }

    fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        let answer = self.network.read(cx).request(command);
        cx.spawn(async move |this, cx| {
            if let Err(error) = answer.await {
                let _ = this.update(cx, |this, cx| {
                    this.failure = Some(error.to_string().into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn handle(&mut self, event: SignInEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SignInEvent::Page(page) => {
                let gives_code = page.gives_code;
                self.page = Some(page);
                if gives_code && !self.shows_terminal {
                    self.code
                        .update(cx, |code, cx| code.set_value("", window, cx));
                    self.code.update(cx, |code, cx| code.focus(window, cx));
                }
            }
            SignInEvent::Output(output) => self.terminal.process(output.expose().as_bytes()),
            SignInEvent::Failed(reason) => self.failure = Some(reason.into()),
            SignInEvent::Finished => {
                if self.login.take().is_some() {
                    self.network.update(cx, |network, cx| {
                        network.set_open_sign_in(None, cx);
                        network.refresh(cx);
                    });
                    window.close_dialog(cx);
                }
            }
        }

        cx.notify();
    }

    /// Whether there was still something to cancel.
    fn cancel(&mut self, cx: &mut Context<Self>) -> bool {
        if self.login.take().is_none() {
            return false;
        }

        self.network.update(cx, |network, cx| {
            network.set_open_sign_in(None, cx);
            drop(network.request(Command::CancelSignIn));
        });
        true
    }

    fn wants_code(&self) -> bool {
        self.page.as_ref().is_some_and(|page| page.gives_code)
    }

    fn send_code(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.wants_code() || self.failure.is_some() {
            return;
        }

        let code = self.code.read(cx).value().trim().to_owned();
        if code.is_empty() {
            self.code_error = Some("Enter the code from the page".into());
            cx.notify();
            return;
        }

        self.code_error = None;
        self.is_code_sent = true;
        let input = Secret::new(code + "\r");
        self.send(Command::SendSignInInput(input), cx);
        cx.notify();
    }

    fn type_into_terminal(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let is_paste = keystroke.key == "v" && keystroke.modifiers.control;
        let typed = if is_paste {
            cx.read_from_clipboard().and_then(|item| item.text())
        } else {
            typed(keystroke)
        };
        if let Some(typed) = typed {
            cx.stop_propagation();
            self.scrolled_to = None;
            cx.notify();
            self.send(Command::SendSignInInput(Secret::new(typed)), cx);
        }
    }

    fn page(&self, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let Some(page) = &self.page else {
            return div()
                .id("starting")
                .test_support()
                .role(Role::Status)
                .aria_label("Starting the sign-in")
                .h_flex()
                .gap_2()
                .text_color(colours.muted)
                .child(Spinner::new())
                .child("Starting the sign-in")
                .into_any_element();
        };

        let address = page.address.expose().to_owned();
        let open = address.clone();
        let is_web = ["https://", "http://"]
            .iter()
            .any(|scheme| address.starts_with(scheme));
        let step = |text: &'static str| {
            div()
                .text_size(theme::small_text(cx))
                .text_color(colours.muted)
                .child(text)
        };
        let to_enter = page.code.as_ref().map(|code| {
            let code = code.expose().to_owned();
            div()
                .v_flex()
                .gap(px(5.))
                .child(step("2. Enter this code there"))
                .child(
                    div()
                        .h_flex()
                        .gap_2()
                        .child(
                            div()
                                .id("code-to-enter")
                                .test_support()
                                .role(Role::Status)
                                .aria_label(SharedString::from(code.clone()))
                                .text_size(ui_appearance::text(px(20.), cx))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(code.clone()),
                        )
                        .child(
                            Clipboard::new("copy-code")
                                .accessibility_label("Copy code")
                                .value(code),
                        ),
                )
        });
        div()
            .v_flex()
            .gap_4()
            .child(
                div()
                    .v_flex()
                    .gap(px(5.))
                    .child(step("1. Open this page and approve"))
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .when(is_web, |this| {
                                this.child(
                                    Button::new("open-page")
                                        .primary()
                                        .icon(icon(icons::OPEN))
                                        .label("Open sign-in page")
                                        .on_click(move |_, _, cx| cx.open_url(&open)),
                                )
                            })
                            .child(
                                dialog_button("copy-link", "Copy link", cx)
                                    .icon(icon(icons::COPY))
                                    .on_click(move |_, _, cx| {
                                        let link = ClipboardItem::new_string(address.clone());
                                        cx.write_to_clipboard(link);
                                    }),
                            ),
                    ),
            )
            .children(to_enter)
            .when(page.gives_code, |this| {
                let error = self.code_error.as_ref();
                this.child(text_field(
                    "2. Paste the code it gives you",
                    &self.code,
                    error,
                    cx,
                ))
            })
            .into_any_element()
    }

    fn width(&self, cx: &App) -> Pixels {
        if !self.shows_terminal || self.failure.is_some() {
            return DIALOG_WIDTH;
        }

        row_width(cx) + (TERMINAL_PADDING + DIALOG_PADDING) * 2.
    }

    /// Scrolls to the first text, or further if the cursor is out of sight there.
    /// A person can scroll away until the text or the cursor moves, or they type.
    fn scroll_terminal(&mut self, line: Pixels, height: Pixels) {
        let screen = self.terminal.screen();
        let mut rows = (0_u16..).zip(screen.rows(0, TERMINAL_COLUMNS.get()));
        let first = rows.find(|(_, row)| !row.trim().is_empty());
        let mut top = first.map_or(px(0.), |(row, _)| line * f32::from(row));
        if !screen.hide_cursor() {
            let (row, _) = screen.cursor_position();
            let below_cursor = line * f32::from(row + 1);
            top = top.max(below_cursor - (height - TERMINAL_PADDING * 2.));
        }

        if self.scrolled_to != Some((top, height)) {
            self.scrolled_to = Some((top, height));
            let left = self.terminal_scroll.offset().x;
            self.terminal_scroll.set_offset(point(left, -top));
        }
    }

    fn terminal(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let line = ui_appearance::text(px(16.), cx);
        let whole = line * f32::from(TERMINAL_ROWS.get()) + TERMINAL_PADDING * 2.;
        let room = window.viewport_size().height - ui_appearance::text(AROUND_TERMINAL, cx);
        let height = whole.min(room);
        self.scroll_terminal(line, height);

        let colours = *palette(cx);
        let width = row_width(cx);
        let screen = self.terminal.screen();
        let text = screen.contents();
        let rows = screen.rows(0, TERMINAL_COLUMNS.get()).enumerate();
        let rows = rows.map(|(place, row)| {
            div()
                .id(("terminal-row", place))
                .test_support()
                .w(width)
                .h(line)
                .child(row)
        });
        let rows: Vec<_> = rows.collect();
        div()
            .id("terminal")
            .test_support()
            .role(Role::Terminal)
            .aria_label(SharedString::from(format!("Terminal\n{text}")))
            .track_focus(&self.terminal_focus)
            .tab_index(0)
            .on_key_down(cx.listener(|this, event, _, cx| this.type_into_terminal(event, cx)))
            .overflow_scroll()
            .track_scroll(&self.terminal_scroll)
            .h(height)
            .p(TERMINAL_PADDING)
            .bg(colours.code)
            .rounded_md()
            .font_family(theme::code_font(cx))
            .text_size(theme::small_text(cx))
            .line_height(line)
            .whitespace_nowrap()
            .focus_visible(|style| style.bg(colours.side))
            .children(rows)
    }
}

impl Render for SignIn {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let failed = self.failure.is_some();
        let waits = self.is_code_sent && !failed;
        div()
            .v_flex()
            .gap_4()
            .map(|this| match &self.failure {
                Some(reason) => this.child(problem("sign-in", reason.clone(), cx)),
                None if self.shows_terminal => this.child(self.terminal(window, cx)),
                None => this.child(self.page(cx)),
            })
            .child(
                dialog_footer()
                    .when(!failed, |this| {
                        let label = match self.shows_terminal {
                            true => "Use the page instead",
                            false => "Use terminal instead",
                        };
                        this.child(
                            Button::new("terminal-instead")
                                .ghost()
                                .label(label)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.shows_terminal = !this.shows_terminal;
                                    if this.shows_terminal {
                                        this.terminal_focus.focus(window, cx);
                                    }

                                    cx.notify();
                                })),
                        )
                    })
                    .child(dialog_button("cancel", "Cancel", cx).on_click(cx.listener(
                        |this, _, window, cx| {
                            if this.cancel(cx) {
                                window.close_dialog(cx);
                            }
                        },
                    )))
                    .when(failed, |this| {
                        this.child(
                            Button::new("again")
                                .primary()
                                .label("Try again")
                                .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                        )
                    })
                    .when(
                        !failed && !self.shows_terminal && self.wants_code(),
                        |this| {
                            this.child(
                                Button::new("send-code")
                                    .primary()
                                    .label("Sign in")
                                    .loading(waits)
                                    .disabled(waits)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.send_code(window, cx);
                                    })),
                            )
                        },
                    ),
            )
    }
}

fn row_width(cx: &App) -> Pixels {
    let size = theme::small_text(cx);
    let text_system = cx.text_system();
    let font = text_system.resolve_font(&font(theme::code_font(cx)));
    let column = text_system.ch_advance(font, size).unwrap_or(size);
    (column * f32::from(TERMINAL_COLUMNS.get())).ceil()
}

/// What a terminal sends for a key.
fn typed(keystroke: &Keystroke) -> Option<String> {
    let modifiers = &keystroke.modifiers;
    if modifiers.control && !modifiers.alt {
        let letter = keystroke.key.bytes().next()?;
        let is_letter = keystroke.key.len() == 1 && letter.is_ascii_lowercase();
        return is_letter.then(|| char::from(letter - b'a' + 1).to_string());
    }

    let sequence = match keystroke.key.as_str() {
        "tab" | "escape" => return None,
        "enter" => "\r",
        "backspace" => "\x7f",
        "up" => "\x1b[A",
        "down" => "\x1b[B",
        "right" => "\x1b[C",
        "left" => "\x1b[D",
        "space" => " ",
        _ => return keystroke.key_char.clone(),
    };
    Some(sequence.to_owned())
}
