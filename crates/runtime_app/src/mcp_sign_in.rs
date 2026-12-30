//! Signs in to an MCP server with the browser, or with a token.

use gpui_kit::{
    component::{
        StyledExt, WindowExt,
        button::{Button, ButtonVariants},
        clipboard::Clipboard,
        input::{InputState, Textarea, TextareaState},
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_client::browser::RETURN_ADDRESS;
use runtime_protocol::{
    app::NetworkIdentity,
    command::{Command, Reply, SecretChange},
    id::McpServerId,
    mcp::{self, Secret, ServerState, SignInFor},
    settings::{McpServer, McpServerKind},
};

use ui_appearance::{palette, spoken};

use crate::{
    icons::{self, icon},
    mcp_person::{MatchGroups, ask_to_replace, match_groups_after, matches_lost, signed_in},
    network::Network,
    theme,
    widgets::{
        DIALOG_WIDTH, DialogTitle, busy, dialog_button, dialog_footer, field, is_closing,
        open_dialog, pick, problem, select, text_field,
    },
};

/// Stands in the field of a secret that is saved, which nobody can read back.
const HIDDEN: char = '\u{2022}';
const HIDDEN_LENGTH: usize = 12;

const UNKNOWN_ANSWER: &str = "Runtime gave an answer this app does not know. Update this app";

/// Why the person signs in.
pub enum Wanted {
    Login,
    /// The person corrects the client ID first.
    OtherClient,
    /// The tool that was called needs more than the login may do.
    More {
        permissions: Vec<String>,
        tool: Option<String>,
    },
}

enum Step {
    /// Says what a sign-in of a person allows, before anything is asked of Runtime.
    Choose,
    /// The person adds the whole network to the server, which gives a token.
    AddNetwork,
    /// Says what the server asks for, before anything opens.
    Explain {
        tool: Option<String>,
    },
    Starting,
    /// The person approves it in the browser.
    Browser {
        address: String,
    },
    /// The person registers Runtime with the server first.
    Register {
        return_address: String,
    },
    /// The person corrects what they registered.
    ChangeClient,
    Token,
    /// It could not start.
    Failed(SharedString),
}

pub struct McpSignIn {
    network: Entity<Network>,
    id: McpServerId,
    server: McpServer,
    /// The address was entered just now, so nothing the server did before counts.
    is_new_address: bool,
    permissions: Vec<String>,
    step: Step,
    /// Whose chats the sign-in is for. `None` for a server that knows nothing of groups.
    access: Option<SignInFor>,
    offers_choice: bool,
    /// The server can be used by a person as themselves.
    has_person: bool,
    /// Runtime was asked to start a sign-in that may still be open.
    is_started: bool,
    /// The server disconnected Runtime, and its instructions are still used.
    was_disconnected: bool,
    /// What the server knows the network by, once Runtime has told it.
    identity: Option<NetworkIdentity>,
    network_id: Entity<TextareaState>,
    public_key: Entity<TextareaState>,
    returned: Entity<InputState>,
    client_id: Entity<InputState>,
    client_secret: Entity<InputState>,
    /// When the dialog opened.
    had_client_secret: bool,
    token: Entity<InputState>,
    /// What is wrong, and with which field.
    error: Option<(Field, SharedString)>,
    is_busy: bool,
    is_over: bool,
    /// What the sign-in does now. A new step ends it.
    working: Option<Task<()>>,
    waiting_for_browser: Option<Task<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Returned,
    ClientId,
    Token,
    Form,
}

impl McpSignIn {
    pub fn open(
        network: Entity<Network>,
        (id, server): (McpServerId, McpServer),
        is_new_address: bool,
        wanted: Wanted,
        window: &mut Window,
        cx: &mut App,
    ) {
        let name = server.name.clone();
        let known = network.read(cx);
        let is_cut_off = known.mcp_status(id).is_some_and(|status| {
            status.state == ServerState::NeedsLogin && status.has_saved_instructions
        });
        let has_person = known.person(id).is_some();
        let offers_instructions = known.offers_instructions(id);
        let is_login = matches!(wanted, Wanted::Login);
        let asks_first = is_login && has_person;
        let adds_network = is_login && offers_instructions && !has_person;
        let was_disconnected = is_login && offers_instructions && is_cut_off && !is_new_address;
        let offers_choice = asks_first || adds_network;
        let signed_in_for = known.mcp_status(id).and_then(|status| status.signed_in_for);
        let access = match wanted {
            _ if offers_choice => Some(SignInFor::Network),
            Wanted::More { .. } if has_person || offers_instructions => signed_in_for,
            _ => None,
        };
        let title = match wanted {
            _ if was_disconnected && adds_network => format!("Reconnect {name}").into(),
            _ if adds_network => format!("Connect {name}").into(),
            Wanted::Login => DialogTitle::About("Sign in to", icons::MCP, name.into()),
            Wanted::More { .. } => {
                DialogTitle::About("Give more access to", icons::MCP, name.into())
            }
            Wanted::OtherClient => format!("Change the client ID of {name}").into(),
        };
        let client_id = client_of(&server).unwrap_or_default().to_owned();
        let status = network.read(cx).mcp_status(id);
        let had_client_secret = status.is_some_and(|status| status.has_client_secret);
        let changes_client = matches!(wanted, Wanted::OtherClient);
        let hidden = if changes_client && had_client_secret {
            HIDDEN.to_string().repeat(HIDDEN_LENGTH)
        } else {
            String::new()
        };
        let (step, permissions) = match wanted {
            _ if asks_first => (Step::Choose, Vec::new()),
            _ if adds_network => (Step::AddNetwork, Vec::new()),
            Wanted::Login => (Step::Starting, Vec::new()),
            Wanted::OtherClient => (Step::ChangeClient, Vec::new()),
            Wanted::More { permissions, tool } => (Step::Explain { tool }, permissions),
        };
        let view = cx.new(|cx| Self {
            network,
            id,
            server,
            is_new_address,
            permissions,
            step,
            access,
            offers_choice,
            has_person,
            is_started: false,
            was_disconnected,
            identity: None,
            network_id: cx.new(|cx| TextareaState::new(window, cx)),
            public_key: cx.new(|cx| TextareaState::new(window, cx)),
            returned: cx.new(|cx| InputState::new(window, cx)),
            client_id: cx.new(|cx| InputState::new(window, cx).default_value(client_id)),
            client_secret: cx.new(|cx| {
                let secret = InputState::new(window, cx).masked(true);
                secret.default_value(hidden)
            }),
            had_client_secret,
            token: cx.new(|cx| InputState::new(window, cx).masked(true)),
            error: None,
            is_busy: false,
            is_over: false,
            working: None,
            waiting_for_browser: None,
        });
        let submit = view.clone();
        let closed = view.clone();
        let first = view.update(cx, |this, cx| match this.step {
            Step::Starting => {
                this.start(false, window, cx);
                None
            }
            Step::AddNetwork => {
                this.read_identity(window, cx);
                Some(this.token.clone())
            }
            _ => changes_client.then(|| this.client_id.clone()),
        });
        open_dialog(
            title,
            DIALOG_WIDTH,
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            move |cx| closed.update(cx, |this, cx| this.cancel(cx)),
            window,
            cx,
        );
        if let Some(first) = first {
            first.update(cx, |first, cx| first.focus(window, cx));
        }
    }

    /// Does nothing once it has finished.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.working = None;
        self.waiting_for_browser = None;
        if !self.is_over && self.is_started {
            let server = self.id;
            let command = Command::Mcp(mcp::Request::CancelSignIn { server });
            drop(self.network.read(cx).request(command));
        }

        self.is_over = true;
    }

    /// A single group is connected like any other server.
    fn choose_access(&mut self, access: SignInFor, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.access.replace(access);
        if before == Some(access) || self.is_busy {
            self.access = before;
            return;
        }

        match access {
            _ if self.has_person => {
                if self.is_started {
                    self.stop_sign_in(cx);
                }

                self.working = None;
                self.error = None;
                self.step = Step::Choose;
            }
            SignInFor::Network => {
                self.stop_sign_in(cx);
                self.step = Step::AddNetwork;
                self.read_identity(window, cx);
            }
            SignInFor::Group(_) if before == Some(SignInFor::Network) => {
                self.start(false, window, cx);
            }
            SignInFor::Group(_) => {}
        }

        cx.notify();
    }

    fn read_identity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        if self.identity.is_some() {
            return;
        }

        let answer = self.network.read(cx).request(Command::NetworkIdentity);
        self.working = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match answer {
                    Ok(Reply::NetworkIdentity(identity)) => {
                        this.network_id.update(cx, |text, cx| {
                            text.set_value(identity.id.clone(), window, cx);
                        });
                        this.public_key.update(cx, |text, cx| {
                            text.set_value(identity.key.as_str().to_owned(), window, cx);
                        });
                        this.identity = Some(identity);
                    }
                    Ok(_) => this.error = Some((Field::Form, UNKNOWN_ANSWER.into())),
                    Err(error) => this.error = Some((Field::Form, error.to_string().into())),
                }

                cx.notify();
            });
        }));
    }

    fn start(&mut self, opens_page: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.step = Step::Starting;
        self.is_started = true;
        self.error = None;
        self.is_busy = false;
        self.waiting_for_browser = None;
        let command = Command::Mcp(mcp::Request::StartSignIn {
            server: self.id,
            return_address: RETURN_ADDRESS.to_owned(),
            more_permissions: self.permissions.clone(),
            sign_in_for: self.access,
        });
        let answer = self.network.read(cx).request(command);
        self.working = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match answer {
                    Ok(Reply::Mcp(mcp::Reply::SignInStarted { address })) => {
                        if opens_page && is_web(&address) {
                            cx.open_url(&address);
                        }

                        this.step = Step::Browser { address };
                        this.wait_for_browser(window, cx);
                    }
                    Ok(Reply::Mcp(mcp::Reply::NeedsClient { return_address })) => {
                        this.step = Step::Register { return_address };
                        this.client_id
                            .update(cx, |client, cx| client.focus(window, cx));
                    }
                    Ok(_) => {
                        this.step = Step::Failed(UNKNOWN_ANSWER.into());
                    }
                    Err(error) => this.step = Step::Failed(error.to_string().into()),
                }

                cx.notify();
            });
        }));
        cx.notify();
    }

    fn wait_for_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let returned = self.network.read(cx).browser_return();
        self.waiting_for_browser = Some(cx.spawn_in(window, async move |this, cx| {
            if let Some(returned) = returned.await {
                let _ = this.update_in(cx, |this, window, cx| this.finish(returned, window, cx));
            }
        }));
    }

    fn finish(&mut self, returned_to: Secret, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }

        let server = self.id;
        let request = mcp::Request::FinishSignIn {
            server,
            returned_to,
        };
        self.ask(
            vec![Command::Mcp(request)],
            window,
            cx,
            |this, answer, window, cx| match answer {
                Ok(Some(Reply::Mcp(mcp::Reply::SignedIn {
                    kept_matches: false,
                }))) => {
                    this.is_over = true;
                    this.is_busy = true;
                    let page = match_groups_after(this.network.read(cx), this.id);
                    this.working = Some(cx.spawn_in(window, async move |this, cx| {
                        let page = page.await;
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.close(window, cx);
                            if let Some(page) = page {
                                let name = this.server.name.clone();
                                window.defer(cx, move |window, cx| {
                                    MatchGroups::open(name, page, window, cx);
                                });
                            }
                        });
                    }));
                }
                Ok(Some(Reply::Mcp(mcp::Reply::AsksToReplace { attempt }))) => {
                    let network = this.network.clone();
                    let (server, name) = (this.id, this.server.name.clone());
                    this.close(window, cx);
                    window.defer(cx, move |window, cx| {
                        ask_to_replace(network, server, name, attempt, window, cx);
                    });
                }
                Ok(_) => this.close(window, cx),
                Err(error) => {
                    this.error = Some((Field::Returned, error));
                    this.wait_for_browser(window, cx);
                }
            },
        );
    }

    /// Asks one after the other, until one is refused, and hands on the last answer.
    fn ask(
        &mut self,
        commands: Vec<Command>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(
            &mut Self,
            Result<Option<Reply>, SharedString>,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
    ) {
        self.error = None;
        self.is_busy = true;
        let network = self.network.clone();
        self.working = Some(cx.spawn_in(window, async move |this, cx| {
            let mut result = Ok(None);
            for command in commands {
                let answer = network.update(cx, |network, _| network.request(command));
                match answer.await {
                    Ok(reply) => result = Ok(Some(reply)),
                    Err(error) => {
                        result = Err(error.to_string().into());
                        break;
                    }
                }
            }

            let _ = this.update_in(cx, |this, window, cx| {
                this.is_busy = false;
                then(this, result, window, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_over = true;
        self.network.update(cx, |network, cx| network.refresh(cx));
        window.close_dialog(cx);
    }

    fn typed(field: &Entity<InputState>, cx: &App) -> String {
        field.read(cx).value().trim().to_owned()
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        if self.is_busy {
            return;
        }

        match &self.step {
            Step::Choose | Step::Explain { .. } => self.start(true, window, cx),
            Step::Browser { .. } => {
                let returned = Self::typed(&self.returned, cx);
                if returned.is_empty() {
                    let error = "Paste the address the browser ended on";
                    self.complain(Field::Returned, error, cx);
                    return;
                }

                self.finish(Secret::new(returned), window, cx);
            }
            Step::Register { .. } | Step::ChangeClient => self.register(window, cx),
            Step::AddNetwork if self.identity.is_none() => {
                self.read_identity(window, cx);
                cx.notify();
            }
            Step::AddNetwork | Step::Token => self.save_token(window, cx),
            Step::Failed(_) => self.start(false, window, cx),
            Step::Starting => {}
        }
    }

    fn complain(&mut self, field: Field, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some((field, error.into()));
        cx.notify();
    }

    fn register(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let client_id = Self::typed(&self.client_id, cx);
        let secret = Self::typed(&self.client_secret, cx);
        if client_id.is_empty() {
            self.complain(Field::ClientId, "Enter the client ID", cx);
            return;
        }

        let typed = secret.replace(HIDDEN, "");
        let changed = if secret.is_empty() {
            self.had_client_secret.then_some(None)
        } else {
            (!typed.is_empty()).then(|| Some(Secret::new(typed)))
        };
        let server = self.id;
        let change = changed.map(|secret| SecretChange::McpClient { server, secret });
        let commands = change.map(Command::SetSecret).into_iter().collect();
        self.ask(
            commands,
            window,
            cx,
            |this, answer, window, cx| match answer {
                Ok(_) => this.save_client_id(client_id, window, cx),
                Err(error) => this.error = Some((Field::Form, error)),
            },
        );
    }

    /// Runtime asks for a client only until it has an ID, so this comes last.
    fn save_client_id(&mut self, client_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.is_busy = true;
        let server = self.id;
        let saved = self.network.update(cx, |network, cx| {
            network.set_client_id(server, client_id, cx)
        });
        self.working = Some(cx.spawn_in(window, async move |this, cx| {
            let is_saved = saved.await == Ok(true);
            let _ = this.update_in(cx, |this, window, cx| {
                this.is_busy = false;
                match this.step {
                    _ if !is_saved => {}
                    Step::ChangeClient => {
                        this.close(window, cx);
                        let network = this.network.clone();
                        let server = (this.id, this.server.clone());
                        let is_new_address = this.is_new_address;
                        window.defer(cx, move |window, cx| {
                            Self::open(network, server, is_new_address, Wanted::Login, window, cx);
                        });
                    }
                    _ => this.start(false, window, cx),
                }

                cx.notify();
            });
        }));
    }

    fn save_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let token = Self::typed(&self.token, cx);
        if token.is_empty() {
            self.complain(Field::Token, "Enter the token", cx);
            return;
        }

        let command = Command::SetSecret(SecretChange::McpToken {
            server: self.id,
            token: Some(Secret::new(token)),
        });
        self.ask(
            vec![command],
            window,
            cx,
            |this, answer, window, cx| match answer {
                Ok(_) => this.close(window, cx),
                Err(error) => this.error = Some((Field::Form, error)),
            },
        );
    }

    fn stop_sign_in(&mut self, cx: &mut Context<Self>) {
        let server = self.id;
        let command = Command::Mcp(mcp::Request::CancelSignIn { server });
        drop(self.network.read(cx).request(command));
        self.working = None;
        self.waiting_for_browser = None;
        self.error = None;
        self.is_busy = false;
        self.is_started = false;
    }

    fn use_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_started {
            self.stop_sign_in(cx);
        }

        let adds_network = self.has_person
            && self.access == Some(SignInFor::Network)
            && self.network.read(cx).offers_instructions(self.id);
        if adds_network {
            self.step = Step::AddNetwork;
            self.read_identity(window, cx);
        } else {
            self.step = Step::Token;
        }

        self.token.update(cx, |token, cx| token.focus(window, cx));
        cx.notify();
    }

    fn error_of(&self, field: Field) -> Option<&SharedString> {
        let error = self.error.as_ref();
        error.filter(|(of, _)| *of == field).map(|(_, error)| error)
    }

    fn access(&self, chosen: SignInFor, cx: &mut Context<Self>) -> Div {
        let label = if self.has_person { "For" } else { "Access" };
        let groups = self.network.read(cx).groups().into_iter();
        let groups =
            groups.filter_map(|(id, group)| Some((group.name.into(), SignInFor::Group(Some(id?)))));
        let all = ("All groups".into(), SignInFor::Network);
        let options: Vec<(SharedString, SignInFor)> = std::iter::once(all).chain(groups).collect();
        let mut named = options.iter();
        let name = named.find(|(_, access)| *access == chosen);
        let name = name.map(|(name, _)| name.clone()).unwrap_or_default();
        let button = select("access", label, name, cx);
        let choose = cx.listener(|this, access: &SignInFor, window, cx| {
            this.choose_access(*access, window, cx);
        });
        let menu = pick(button, options, Some(chosen), move |access, window, cx| {
            choose(&access, window, cx);
        });
        field(label, menu, cx)
    }

    /// Says before a token is saved that it ends the sign-in of a person.
    fn signs_out(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let status = self.network.read(cx).mcp_status(self.id);
        let person = status.and_then(signed_in)?;
        let name = &self.server.name;
        let lost = matches_lost(person);
        let text = format!("This signs Mycelium Runtime out of {name}.{lost}");
        let shown = div().child(text.clone());
        Some(spoken(shown, "signs-out", Role::Note, text))
    }

    fn network_to_add(&self, cx: &App) -> AnyElement {
        let name = &self.server.name;
        let text = format!(
            "In {name}, open Settings, then Connected apps. Add this network and paste the token below."
        );
        let copied = [
            ("Network ID", &self.network_id, 32.),
            ("Public key (JWK)", &self.public_key, 64.),
        ];
        let copied = copied.map(|(label, text, height)| self.to_copy(label, text, height, cx));
        let error = self.error_of(Field::Token);
        div()
            .v_flex()
            .gap_4()
            .child(text)
            .children(copied)
            .children(self.signs_out(cx))
            .child(text_field("Connection token", &self.token, error, cx))
            .into_any_element()
    }

    fn to_copy(
        &self,
        label: &'static str,
        text: &Entity<TextareaState>,
        height: f32,
        cx: &App,
    ) -> Div {
        let colours = *palette(cx);
        let value = text.read(cx).value();
        let shown = div()
            .flex_1()
            .min_w_0()
            .bg(colours.raised)
            .border_b_1()
            .border_color(colours.control)
            .font_family(theme::code_font(cx))
            .child(
                Textarea::new(text)
                    .appearance(false)
                    .readonly(true)
                    .h(ui_appearance::row(px(height), cx))
                    .aria_label(label),
            );
        let copy = dialog_button(ElementId::Name(format!("copy-{label}").into()), "Copy", cx)
            .accessibility_label(format!("Copy {label}"))
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
            });
        let line = div().h_flex().gap(px(10.)).child(shown).child(copy);
        field(label, line, cx)
    }

    fn explanation(&self, tool: Option<&String>, cx: &App) -> AnyElement {
        let name = &self.server.name;
        let subject = tool.unwrap_or(name);
        let text = format!("{subject} needs access you haven't given. Signing in again adds it.");
        let permissions = self.permissions.iter().map(|permission| {
            div()
                .font_family(theme::code_font(cx))
                .text_size(theme::small_text(cx))
                .child(permission.clone())
        });
        div()
            .v_flex()
            .gap_4()
            .child(text)
            .child(field(
                format!("New access {name} asks for"),
                div().children(permissions),
                cx,
            ))
            .into_any_element()
    }

    fn browser(&self, address: &str, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let open = address.to_owned();
        let link = address.to_owned();
        let waiting = "Waiting for you to approve it in the browser.";
        let returned = "Opened it on another device? Paste the address it ended on";
        div()
            .v_flex()
            .gap_4()
            .child(
                div()
                    .h_flex()
                    .gap(px(7.))
                    .when(is_web(address), |this| {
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
                                let link = ClipboardItem::new_string(link.clone());
                                cx.write_to_clipboard(link);
                            }),
                    ),
            )
            .child(
                div()
                    .id("waiting")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(waiting)
                    .h_flex()
                    .gap(px(7.))
                    .text_color(colours.muted)
                    .child(icon(icons::BACKUP).size_4().flex_none())
                    .child(waiting),
            )
            .child(text_field(
                returned,
                &self.returned,
                self.error_of(Field::Returned),
                cx,
            ))
            .into_any_element()
    }

    fn registration(&self, return_address: &str, cx: &App) -> AnyElement {
        let colours = *palette(cx);
        let name = &self.server.name;
        let text = format!(
            "{name} doesn't accept new apps automatically. Register Mycelium Runtime with it, then enter the details it gives you."
        );
        let code = div()
            .h_flex()
            .gap(px(10.))
            .px(px(14.))
            .py_2()
            .rounded_md()
            .bg(colours.code)
            .font_family(theme::code_font(cx))
            .text_size(theme::small_text(cx))
            .child(div().flex_1().min_w_0().child(return_address.to_owned()))
            .child(
                Clipboard::new("copy-address")
                    .accessibility_label("Copy redirect address")
                    .value(return_address.to_owned()),
            );
        div()
            .v_flex()
            .gap_4()
            .child(text)
            .child(field("Redirect address to register", code, cx))
            .child(self.client(cx))
            .into_any_element()
    }

    fn client(&self, cx: &App) -> Div {
        div()
            .v_flex()
            .gap_4()
            .child(text_field(
                "Client ID",
                &self.client_id,
                self.error_of(Field::ClientId),
                cx,
            ))
            .child(text_field(
                "Client secret, if it gave you one",
                &self.client_secret,
                None,
                cx,
            ))
    }
}

impl Render for McpSignIn {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let chosen = self.access.filter(|_| self.offers_choice);
        let access = chosen.map(|chosen| self.access(chosen, cx));
        let disconnected = self.was_disconnected.then(|| {
            let name = &self.server.name;
            let again = if self.has_person {
                "Sign in again"
            } else {
                "Reconnect"
            };
            let text = format!(
                "{name} disconnected this network. Chats still use the last saved instructions. {again} to receive updates."
            );
            let shown = div().child(text.clone());
            spoken(shown, "disconnected", Role::Alert, text)
        });
        let content = match &self.step {
            Step::Choose => {
                let network = self.network.read(cx);
                let name = &self.server.name;
                let is_for_all = self.access == Some(SignInFor::Network);
                let status = network.mcp_status(self.id).filter(|_| is_for_all);
                let replaced = status.and_then(|status| match status.signed_in_for {
                    Some(SignInFor::Group(group)) => Some(group),
                    _ => None,
                });
                let replaced = replaced.and_then(|replaced| {
                    let mut groups = network.groups().into_iter();
                    groups.find(|(id, _)| *id == replaced)
                });
                let chats = match replaced {
                    Some((_, group)) => format!(
                        "This replaces the sign-in for {}. Chats in your other groups can then use {name} too, as set under Access.",
                        group.name
                    ),
                    None => "Chats use its tools, each group within its own access.".to_owned(),
                };
                let person = is_for_all.then(|| {
                    "You use it as yourself in Mycelium's windows. Agents in a sandbox can't use your sign-in."
                        .to_owned()
                });
                let lines = [
                    Some(("for-chats", icons::SPEECH, chats)),
                    person.map(|person| ("for-you", icons::ACCOUNTS, person)),
                ];
                let lines = lines.into_iter().flatten().map(|(id, picture, text)| {
                    let line = div()
                        .h_flex()
                        .items_start()
                        .gap_2()
                        .child(
                            icon(picture)
                                .size_4()
                                .flex_none()
                                .mt(px(1.))
                                .text_color(colours.muted),
                        )
                        .child(div().min_w_0().child(text.clone()));
                    spoken(line, id, Role::Note, text)
                });
                div().v_flex().gap_2().children(lines).into_any_element()
            }
            Step::AddNetwork => self.network_to_add(cx),
            Step::Explain { tool } => self.explanation(tool.as_ref(), cx),
            Step::Starting => div()
                .id("starting")
                .test_support()
                .role(Role::Status)
                .aria_label("Starting the sign-in")
                .h_flex()
                .gap_2()
                .text_color(colours.muted)
                .child(Spinner::new())
                .child("Starting the sign-in")
                .into_any_element(),
            Step::Browser { address } => {
                let address = address.clone();
                self.browser(&address, cx)
            }
            Step::Register { return_address } => self.registration(return_address, cx),
            Step::ChangeClient => {
                let name = &self.server.name;
                let status = self.network.read(cx).mcp_status(self.id);
                let is_refused = status.is_some_and(|status| status.is_client_refused);
                let refused = is_refused.then(|| {
                    let text =
                        format!("{name} doesn't know this client ID. Copy it again from {name}.");
                    problem("client", text, cx)
                });
                div()
                    .v_flex()
                    .gap_4()
                    .children(refused)
                    .child(self.client(cx))
                    .into_any_element()
            }
            Step::Token => {
                let error = self.error_of(Field::Token);
                div()
                    .v_flex()
                    .gap_4()
                    .children(self.signs_out(cx))
                    .child(text_field("Token", &self.token, error, cx))
                    .into_any_element()
            }
            Step::Failed(reason) => problem("sign-in", reason.clone(), cx).into_any_element(),
        };
        let failure = self.error_of(Field::Form).cloned();
        let can_use_token = !matches!(
            self.step,
            Step::AddNetwork | Step::Explain { .. } | Step::ChangeClient | Step::Token
        );
        let submit = match &self.step {
            Step::AddNetwork => {
                let has_failed = self.identity.is_none() && failure.is_some();
                let label = match self.was_disconnected {
                    _ if has_failed => "Try again",
                    true => "Reconnect",
                    false => "Connect",
                };
                Some(Button::new("go-on").primary().label(label))
            }
            Step::Choose | Step::Explain { .. } => Some(
                Button::new("go-on")
                    .primary()
                    .icon(icon(icons::OPEN))
                    .label("Open sign-in page"),
            ),
            Step::Starting => None,
            Step::Browser { .. } => Some(dialog_button("go-on", "Finish", cx)),
            Step::Register { .. } => Some(Button::new("go-on").primary().label("Continue")),
            Step::ChangeClient => Some(Button::new("go-on").primary().label("Sign in")),
            Step::Token => Some(Button::new("go-on").primary().label("Save")),
            Step::Failed(_) => Some(Button::new("go-on").primary().label("Try again")),
        };
        let submit = submit.map(|submit| {
            let click = cx.listener(|this, _, window, cx| this.submit(window, cx));
            busy(submit, self.is_busy).on_click(click)
        });
        let words = match &self.step {
            Step::Explain { .. } => "Not now",
            _ => "Cancel",
        };
        let dismiss =
            dialog_button("cancel", words, cx).on_click(cx.listener(|this, _, window, cx| {
                this.cancel(cx);
                window.close_dialog(cx);
            }));
        div()
            .v_flex()
            .gap_4()
            .children(disconnected)
            .children(access)
            .child(content)
            .children(failure.map(|failure| problem("sign-in-form", failure, cx)))
            .child(
                dialog_footer()
                    .when(can_use_token, |this| {
                        this.child(
                            Button::new("use-token")
                                .ghost()
                                .label("Use a token instead")
                                .text_color(colours.muted)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.use_token(window, cx);
                                })),
                        )
                    })
                    .child(dismiss)
                    .children(submit),
            )
    }
}

/// The ID that a person entered for this server.
pub fn client_of(server: &McpServer) -> Option<&str> {
    match &server.kind {
        McpServerKind::Http { client_id, .. } => client_id.as_deref(),
        McpServerKind::Program { .. } => None,
    }
}

fn is_web(address: &str) -> bool {
    ["https://", "http://"]
        .iter()
        .any(|scheme| address.starts_with(scheme))
}
