//! The MCP servers, and which groups may use their tools.

use std::collections::{BTreeMap, HashMap};

use gpui_kit::{
    component::{
        Disableable, StyledExt, WindowExt,
        button::{Button, ButtonVariants},
        input::InputState,
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    command::{Command, Reply},
    id::{GroupId, McpServerId, Timestamp},
    mcp::{
        self, AccountState, AccountStatus, CallFilter, CallPages, McpSecrets, PersonState,
        RouterStatus, Secret, ServerState, ServerStatus,
    },
    settings::{McpServer, McpServerKind, Role as MachineRole, Rule, SettingId},
};

use jiff::{ZonedDateTime, tz::TimeZone};
use ui_appearance::{
    confirm, dialog_footer, field, footer, icon_button, main_button, palette, quiet_button, spoken,
    text_field, times::exact,
};

use crate::{
    accounts::{NameForm, Renamed},
    groups,
    icons::{self, from_paths, icon},
    mcp_calls::CallsPage,
    mcp_person::{can_open, matches_lost, signed_in, where_to_remove},
    mcp_sign_in::{McpSignIn, Wanted, client_of},
    network::{Network, NewMcpServer, without_mcp_server},
    tool_rules::{access_row, rule_select, title_of},
    widgets::{
        self, DialogTitle, after_menu, all_of, badge, banner, banner_button, confirm_delete,
        header, header_with, is_closing, list_entry, list_of, list_title, more, now, row, section,
        switch, whole,
    },
};

pub const CONNECTED: &str = "Connected";
/// What an account is marked with.
const ROUTER: &str = "Router";
/// How long before the login of an account ends its date is shown.
const WARNED_BEFORE_MS: i64 = 14 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// The first one, until the person chooses.
    First,
    Server(McpServerId),
    Calls,
}

pub struct McpPage {
    network: Entity<Network>,
    calls: Entity<CallsPage>,
    shown: Shown,
    /// Shown as soon as it is known, unless something else is chosen first.
    wanted: Option<McpServerId>,
    /// Where its address was typed, filled in as it was.
    typed_in: Option<(McpServerId, TypedIn)>,
    /// The private address that the person was last asked about.
    private: Option<(McpServerId, String)>,
    /// The permissions that the person was last asked about.
    offered: Option<(McpServerId, Vec<String>)>,
    /// `None` for a server that nobody has called.
    last_calls: HashMap<McpServerId, Option<Timestamp>>,
}

impl McpPage {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |_, _, cx| cx.notify()).detach();
        Self {
            calls: cx.new(|cx| CallsPage::new(network.clone(), cx)),
            network,
            shown: Shown::First,
            wanted: None,
            typed_in: None,
            private: None,
            offered: None,
            last_calls: HashMap::new(),
        }
    }

    pub fn show(&mut self, shown: Shown, cx: &mut Context<Self>) {
        self.shown = shown;
        self.wanted = None;
        self.typed_in = None;
        self.network
            .update(cx, |network, _| network.forget_new_addresses());
        self.private = None;
        self.offered = None;
        match shown {
            Shown::Server(server) => drop(self.last_calls.remove(&server)),
            Shown::Calls => self.calls.update(cx, CallsPage::read),
            Shown::First => {}
        }

        cx.notify();
    }

    /// Goes to one server, or stays at what is shown.
    pub fn go_to(&mut self, server: Option<McpServerId>, cx: &mut Context<Self>) {
        if server.is_some() {
            self.show(Shown::First, cx);
        }

        self.wanted = server;
        cx.notify();
    }

    /// As they are listed.
    fn known(&self, cx: &App) -> Vec<McpServerId> {
        let network = self.network.read(cx);
        let internal = network.internal_servers().into_iter().map(|(id, _)| id);
        let (servers, routers) = network.servers_and_routers();
        let servers = servers.into_iter().map(|(id, _)| id);
        let accounts = network.router_accounts().into_iter().map(|(id, ..)| id);
        let routers = routers.into_iter().map(|(id, _)| id);
        internal
            .chain(servers)
            .chain(accounts)
            .chain(routers)
            .collect()
    }

    /// The server that was chosen, or else the first in the list.
    fn selected(&self, cx: &App) -> Option<McpServerId> {
        let known = self.known(cx);
        let mut servers = known.iter();
        let chosen = servers.find(|id| self.shown == Shown::Server(**id));
        chosen.or(known.first()).copied()
    }

    /// `None` if an internal server is selected.
    fn server(&self, cx: &App) -> Option<(McpServerId, McpServer)> {
        let selected = self.selected(cx)?;
        let mut servers = self.network.read(cx).mcp_servers().into_iter();
        servers.find(|(id, _)| *id == selected)
    }

    fn read_last_call(&mut self, server: McpServerId, cx: &mut Context<Self>) {
        if self.last_calls.contains_key(&server) {
            return;
        }

        self.last_calls.insert(server, None);
        let command = Command::Mcp(mcp::Request::ListCalls(CallFilter {
            server: Some(server),
            limit: 1,
            pages: Some(CallPages::Network(None)),
            ..CallFilter::default()
        }));
        let answer = self.network.read(cx).request(command);
        cx.spawn(async move |this, cx| {
            if let Ok(Reply::Mcp(
                mcp::Reply::NetworkCalls { calls, .. } | mcp::Reply::Calls(calls),
            )) = answer.await
            {
                let _ = this.update(cx, |this, cx| {
                    let newest = calls.first().map(|call| call.at);
                    this.last_calls.insert(server, newest);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Opens the sign-in that the shown server waits for: after it was added,
    /// or when it asks for more than it was given.
    fn sign_in_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }

        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let Some((id, server)) = self.server(cx).filter(|_| can_change) else {
            return;
        };
        let Some(status) = network.mcp_status(id).cloned() else {
            return;
        };

        let is_new_address = network.has_new_address(id);
        let has_answered = matches!(
            status.state,
            ServerState::Ready | ServerState::NeedsLogin | ServerState::NeedsPermissions { .. }
        );
        if has_answered && is_new_address {
            self.typed_in = None;
            self.network
                .update(cx, |network, _| network.forget_new_addresses());
        }

        let wanted = match status.state {
            ServerState::NeedsLogin if is_new_address => Wanted::Login,
            ServerState::NeedsPermissions { permissions, tool } => {
                let asked = Some((id, permissions.clone()));
                if self.offered == asked {
                    return;
                }

                self.offered = asked;
                let mut tools = status.tools.iter();
                let known = tools.find(|known| Some(&known.tool) == tool.as_ref());
                let tool = known.map(title_of).or(tool);
                Wanted::More { permissions, tool }
            }
            ServerState::PrivateAddress { host } => {
                let asked = Some((id, host.clone()));
                if self.private != asked {
                    self.private = asked;
                    PrivateAddress::open(cx.entity(), id, host, window, cx);
                }

                return;
            }
            _ => return,
        };
        let network = self.network.clone();
        McpSignIn::open(network, (id, server), is_new_address, wanted, window, cx);
    }

    /// Returns to where the address was typed.
    fn change_address(&mut self, id: McpServerId, window: &mut Window, cx: &mut Context<Self>) {
        let typed_in = self.typed_in.take_if(|(typed, _)| *typed == id);
        let typed_in = typed_in.map(|(_, form)| form);
        if matches!(typed_in, Some(TypedIn::New(_))) {
            self.show(Shown::First, cx);
            self.network.update(cx, |network, cx| {
                network.save(move |network| Some(without_mcp_server(network, id)), cx);
            });
        }

        window.defer(cx, move |window, cx| match typed_in {
            Some(TypedIn::New(form)) => ServerForm::show(form, window, cx),
            Some(TypedIn::Replaced(form)) => AddressForm::show(form, window, cx),
            None => {}
        });
    }

    fn sign_in(
        &self,
        id: McpServerId,
        wanted: Wanted,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut servers = self.network.read(cx).mcp_servers().into_iter();
        if let Some(server) = servers.find(|(known, _)| *known == id) {
            let network = self.network.clone();
            let status = network.read(cx).mcp_status(id);
            let is_refused = status.is_some_and(|status| status.is_client_refused);
            let wanted = match wanted {
                Wanted::Login if is_refused => Wanted::OtherClient,
                wanted => wanted,
            };
            McpSignIn::open(network, server, false, wanted, window, cx);
        }
    }

    fn list(
        &self,
        shown: Option<McpServerId>,
        can_change: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let network = self.network.read(cx);
        let shows_calls = self.shown == Shown::Calls;
        let internal = network.internal_servers();
        let (servers, routers) = network.servers_and_routers();
        let accounts = network.router_accounts();
        let has_internal = !internal.is_empty();
        let has_routers = !routers.is_empty();
        let title = |title| list_title(title, cx).px(px(10.)).pb(px(5.));
        let picture = |picture: &[u8]| icon(picture).size_4().flex_none().into_any_element();
        let mut entries = Vec::new();
        if has_internal {
            entries.push(title("Internal").pt_1());
        }

        for (id, name) in internal {
            let is_shown = !shows_calls && shown == Some(id);
            entries.push(
                list_entry(format!("server-{id}"), name.clone(), is_shown, cx)
                    .gap_2()
                    .child(picture(icons::SERVER))
                    .child(whole("name", name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show(Shown::Server(id), cx);
                    })),
            );
        }

        if has_internal && (!servers.is_empty() || !accounts.is_empty()) {
            entries.push(title("Servers").pt_3());
        }

        let server_entry = |id: McpServerId, name: String, picture: AnyElement| {
            let is_shown = !shows_calls && shown == Some(id);
            let state = network.mcp_status(id).map(|status| state_of(status, cx));
            let state = state.map(|(picture, colour, text)| (picture, colour, text.into()));
            list_entry(format!("server-{id}"), name.clone(), is_shown, cx)
                .gap_2()
                .child(picture)
                .child(whole("name", name))
                .children(state.map(list_state))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.show(Shown::Server(id), cx);
                }))
        };
        for (id, server) in servers {
            entries.push(server_entry(id, server.name, picture(icons::SERVER)));
        }

        for (id, name, account) in accounts {
            let is_shown = !shows_calls && shown == Some(id);
            let state = network.mcp_status(id);
            let state = state.and_then(|status| state_of_account(status, &now(), cx));
            let drawn = picture(&from_paths(&account.icon));
            let shown_name = div().id("name").test_support().min_w_0();
            let named = div()
                .h_flex()
                .flex_wrap()
                .flex_1()
                .min_w_0()
                .gap_x_2()
                .child(shown_name.child(name.clone()))
                .child(badge(ROUTER, is_shown, cx));
            entries.push(
                list_entry(format!("server-{id}"), name.clone(), is_shown, cx)
                    .gap_2()
                    .child(drawn)
                    .child(named)
                    .children(state.map(list_state))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show(Shown::Server(id), cx);
                    })),
            );
        }

        for (at, (id, server)) in routers.into_iter().enumerate() {
            let entry = server_entry(id, server.name, picture(icons::ROUTES));
            entries.push(entry.when(at == 0, |entry| entry.mt(px(8.))));
        }

        let clock = icon(icons::BACKUP).size_4().flex_none();
        let calls = SharedString::from("Calls");
        entries.push(
            list_entry("calls".to_owned(), calls.clone(), shows_calls, cx)
                .gap_2()
                .child(clock)
                .child(whole("name", calls))
                .when(!has_routers, |entry| entry.mt(px(8.)))
                .on_click(cx.listener(|this, _, _, cx| this.show(Shown::Calls, cx))),
        );
        let add = can_change.then(|| {
            icon_button("add", icons::ADD, "Add server", cx).on_click(cx.listener(
                |this, _, window, cx| {
                    let page = cx.entity();
                    ServerForm::open(page, this.network.clone(), window, cx);
                },
            ))
        });
        list_of("MCP", add, entries, window, cx)
    }

    fn details(
        &self,
        id: McpServerId,
        server: &McpServer,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let status = network.mcp_status(id).cloned();
        let name = &server.name;
        let is_removing = network.is_removing(id);
        let state = if is_removing {
            Some((icons::REFRESH, colours.muted, "Signing out"))
        } else {
            status.as_ref().map(|status| state_of(status, cx))
        };
        let state =
            state.map(|(picture, colour, text)| shown_state((picture, colour, text.into())));
        let router = status.as_ref().and_then(|status| status.router.clone());
        let is_router = router.is_some();
        let page = status.as_ref().and_then(openable_page);
        let is_unreachable = status
            .as_ref()
            .is_some_and(|status| matches!(status.state, ServerState::Unreachable(_)));
        let needs_login = status
            .as_ref()
            .is_some_and(|status| status.state == ServerState::NeedsLogin);
        let private_host = status.as_ref().and_then(|status| match &status.state {
            ServerState::PrivateAddress { host } => Some(host.clone()),
            _ => None,
        });
        let private_host = private_host.filter(|_| can_change);
        let has_person = status
            .as_ref()
            .is_some_and(|status| status.person.is_some());
        let elsewhere = network.reachable_instead();
        let elsewhere = elsewhere.filter(|_| needs_login && has_person);
        let elsewhere = elsewhere.map(sign_in_elsewhere);
        let is_said_above = is_router && needs_login && elsewhere.is_none();
        let remains = status.as_ref();
        let remains = remains.and_then(|status| status.old_sign_in_remains.as_ref());
        let old_sign_in = remains.map(|remains| {
            let origin = remains.origin.as_str();
            let host = origin.strip_prefix("https://");
            let host = host.or_else(|| origin.strip_prefix("http://"));
            let text = format!(
                "{} could not be reached. {}",
                host.unwrap_or(origin),
                where_to_remove(remains.removed_at.as_deref())
            );
            banner("old-sign-in", text, cx).when(can_change, |this| {
                this.child(
                    Button::new("close-notice")
                        .link()
                        .label("Close")
                        .accessibility_label("Close the notice")
                        .text_color(colours.on_banner)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.network.update(cx, |network, cx| {
                                network.close_sign_in_notice(id, cx);
                            });
                        })),
                )
            })
        });
        let mentions_need_sign_in = router
            .as_ref()
            .is_some_and(|router| router.mentions_need_sign_in)
            && matches!(server.kind, McpServerKind::Http { mentions: true, .. })
            && status
                .as_ref()
                .is_some_and(|status| is_connected(&status.state));
        let warning = status.as_ref().and_then(|status| warning(name, status));
        let warning = warning.or_else(|| {
            mentions_need_sign_in
                .then(|| "Mentions can't start chats until you sign in again.".to_owned())
        });
        let warning = warning.filter(|_| !is_said_above);
        let warning = warning.map(|text| {
            let try_again = (is_router && is_unreachable && can_change).then(|| {
                banner_button("try-again", "Try again", cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.network.update(cx, |network, cx| {
                            network.try_mcp_server_again(id, cx);
                        });
                    },
                ))
            });
            banner("server-warning", text, cx)
                .children(try_again)
                .when(
                    (needs_login || mentions_need_sign_in) && can_change,
                    |this| {
                        let label = if mentions_need_sign_in {
                            "Sign in again"
                        } else {
                            "Sign in"
                        };

                        this.child(banner_button("sign-in", label, cx).on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.sign_in(id, Wanted::Login, window, cx);
                            },
                        )))
                    },
                )
                .children(elsewhere.map(|sentence| {
                    let shown = div().flex_1().min_w_0().child(sentence.clone());
                    spoken(shown, "sign-in-elsewhere", Role::Note, sentence)
                }))
                .children(private_host.map(|host| {
                    Button::new("connect")
                        .link()
                        .label("Connect")
                        .text_color(colours.on_banner)
                        .on_click(cx.listener(move |_, _, window, cx| {
                            PrivateAddress::open(cx.entity(), id, host.clone(), window, cx);
                        }))
                }))
        });
        let is_offered = is_router && needs_login && can_change && !is_removing;
        let sign_in = is_offered.then(|| {
            main_button("sign-in-router", "Sign in", cx).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.sign_in(id, Wanted::Login, window, cx);
                },
            ))
        });
        let open = page
            .filter(|_| !is_offered)
            .map(|page| open_router_button(page, cx));
        let menu = (can_change && !is_removing).then(|| {
            if is_router {
                self.router_menu(id, server, cx).into_any_element()
            } else {
                self.menu(id, server, cx).into_any_element()
            }
        });
        let title = if is_router {
            header_with(name.clone(), None::<Div>, cx)
        } else {
            header(name.clone(), cx)
        };
        let body = match &router {
            Some(router) => vec![
                self.router_body(id, server, router, can_change, cx)
                    .into_any_element(),
            ],
            None => vec![
                self.facts(id, server, cx).into_any_element(),
                self.access(id, name, can_change, cx).into_any_element(),
            ],
        };
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(warning)
            .children(old_sign_in)
            .child(
                title
                    .children(state)
                    .children(sign_in)
                    .children(open)
                    .children(menu),
            )
            .children(body)
    }

    fn account_details(
        &self,
        status: &ServerStatus,
        account: &AccountStatus,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let (id, router) = (status.server, account.router);
        let network = self.network.read(cx);
        let name = account_name(account);
        let setting = network.setting::<McpServer>(&SettingId::McpServer(router));
        let router_name = setting.map(|setting| setting.name).unwrap_or_default();
        let page = network.mcp_status(router).and_then(openable_page);
        let state = state_of_account(status, &now(), cx).map(shown_state);
        let warning = match status.state {
            ServerState::Unreachable(_) => {
                let text =
                    format!("{router_name} is not answering, so agents cannot use this account.");
                let button = banner_button("try-again", "Try again", cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.network.update(cx, |network, cx| {
                            network.try_mcp_server_again(router, cx);
                        });
                    },
                ));
                Some((text, button))
            }
            ServerState::NeedsLogin => {
                let text =
                    format!("Chats can't use this account until you sign in to {router_name}.");
                let button = banner_button("sign-in", "Sign in", cx).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.sign_in(router, Wanted::Login, window, cx);
                    },
                ));
                Some((text, button))
            }
            _ => None,
        };
        let warning = warning.map(|(text, button)| {
            banner("server-warning", text, cx).children(can_change.then_some(button))
        });
        let last = self.last_calls.get(&id).copied().flatten();
        let last = last.map(|at| fact("Last call", exact(at.0, &now()) + " UTC", cx));
        let lost = status.lost_mentions.as_deref().map(one_line);
        let lost = lost.filter(|lost| !lost.is_empty()).map(|lost| {
            let shown = widgets::state(icons::WARNING, colours.warning, lost.clone());
            let shown = shown.flex_none().px(px(20.)).py_2();
            spoken(shown, "lost-mentions", Role::Note, lost)
        });
        let title = header_with(name.clone(), Some(badge(ROUTER, false, cx)), cx);
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(warning)
            .child(
                title
                    .children(state)
                    .children(page.map(|page| open_router_button(page, cx))),
            )
            .child(
                facts_row()
                    .child(fact("Router", router_name, cx))
                    .children(last),
            )
            .children(lost)
            .child(self.access(id, &name, can_change, cx))
    }

    /// What a router's page shows below its title.
    fn router_body(
        &self,
        id: McpServerId,
        server: &McpServer,
        router: &RouterStatus,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let status = network.mcp_status(id);
        let address = status.and_then(|status| status.shown_address.clone());
        let address = address.map(|address| fact("Address", without_scheme(address), cx));
        let login = status.and_then(login_of).unwrap_or("Not signed in");
        let through = router.reached_through.join(", ");
        let through = (!through.is_empty()).then(|| fact("Reached through", through, cx));
        let answered = router.last_answered_at;
        let answered = answered.map(|at| exact(at.0, &now()) + " UTC");
        let answered = answered.map(|at| fact("Last answered", at, cx));
        let has_accounts = network.accounts_of(id) > 0;
        let has_tools = status.is_some_and(|status| !status.tools.is_empty());
        let is_connected = status.is_some_and(|status| is_connected(&status.state));
        let is_on = matches!(server.kind, McpServerKind::Http { mentions: true, .. });
        let mentions = (router.offers_mentions && has_accounts).then(|| {
            let label = "Mentions can start chats";
            div()
                .h_flex()
                .flex_none()
                .gap_4()
                .px(px(20.))
                .py_4()
                .child(div().flex_1().min_w_0().child(label))
                .child(
                    switch("mentions", label, is_on)
                        .disabled(!can_change)
                        .on_change(cx.listener(move |this, is_on: &bool, _, cx| {
                            let is_on = *is_on;
                            let change = move |server: &mut McpServer| {
                                if let McpServerKind::Http { mentions, .. } = &mut server.kind {
                                    *mentions = is_on;
                                }
                            };
                            this.network.update(cx, |network, cx| {
                                network.change(SettingId::McpServer(id), change, cx);
                            });
                        })),
                )
        });
        let empty = (is_connected && !has_accounts).then(|| {
            let text = "No accounts yet. Add them on the router's page.";
            let shown = div().flex_none().px(px(20.)).py_4();
            let shown = shown.text_color(colours.muted).child(text);
            spoken(shown, "no-accounts", Role::Note, text)
        });
        let access = has_tools.then(|| self.access(id, &server.name, can_change, cx));
        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .child(
                facts_row()
                    .children(address)
                    .child(fact("Login", login.to_owned(), cx))
                    .children(through)
                    .children(answered),
            )
            .children(mentions)
            .children(empty)
            .children(access)
    }

    fn facts(
        &self,
        id: McpServerId,
        server: &McpServer,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let network = self.network.read(cx);
        let status = network.mcp_status(id);
        let place = match &server.kind {
            McpServerKind::Http { .. } => {
                let shown = status.and_then(|status| status.shown_address.clone());
                shown.map(|address| ("Address", without_scheme(address)))
            }
            McpServerKind::Program { command, arguments } => {
                let mut line = vec![command.clone()];
                line.extend(arguments.iter().cloned());
                Some(("Command", line.join(" ")))
            }
        };
        let through = network.machines_with(MachineRole::ControlPlane).join(", ");
        let last = self.last_calls.get(&id).copied().flatten();
        let last = last.map(|at| ("Last call", exact(at.0, &now()) + " UTC"));
        let person = status.and_then(|status| status.person.as_ref());
        let chats = status.filter(|_| person.is_some());
        let chats = chats.and_then(login_of);
        let you = person.map(|person| match person.state {
            PersonState::NotSignedIn => "Not signed in",
            PersonState::SignedIn => "Signed in",
            PersonState::Expired => "Login expired",
        });
        let present = status.filter(|_| !network.is_removing(id));
        let is_present = present.is_some_and(|status| is_connected(&status.state));
        let is_offered =
            is_present && person.is_some_and(|person| person.state != PersonState::SignedIn);
        let mut offer = is_offered.then(|| match network.reachable_instead() {
            None => quiet_button("sign-in-you", "Sign in", cx)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.sign_in(id, Wanted::Login, window, cx);
                }))
                .into_any_element(),
            Some(names) => {
                let sentence = sign_in_elsewhere(names);
                let shown = div().min_w_0().child(sentence.clone());
                spoken(shown, "sign-in-elsewhere", Role::Note, sentence)
                    .w_full()
                    .into_any_element()
            }
        });
        let has_person = person.is_some();
        let facts = [
            place,
            chats.map(|chats| ("Chats", chats.to_owned())),
            you.map(|you| ("You", you.to_owned())),
            Some(("Reached through", through)),
            last,
        ];
        div()
            .flex()
            .flex_none()
            .gap_4()
            .px(px(20.))
            .pt_1()
            .pb(px(6.))
            .children(facts.into_iter().flatten().map(|(label, value)| {
                let name = SharedString::from(format!("{label}: {value}"));
                let share = match label {
                    "Address" if has_person => 1.35,
                    "Address" => 1.9,
                    "Chats" => 0.75,
                    "You" => 1.65,
                    _ => 1.,
                };
                let shown = div().truncate().child(value);
                let control = match offer.take_if(|_| label == "You") {
                    Some(offer) => div()
                        .h_flex()
                        .flex_wrap()
                        .gap_x_2()
                        .child(shown)
                        .child(offer),
                    None => shown,
                };
                field(label, control, cx)
                    .id(label)
                    .test_support()
                    .role(Role::Group)
                    .aria_label(name)
                    .flex_basis(px(0.))
                    .flex_grow(share)
                    .min_w_0()
            }))
    }

    /// What each group may do with the tools.
    fn access(
        &self,
        id: McpServerId,
        name: &str,
        can_change: bool,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let groups = self.network.read(cx).groups();
        let rows: Vec<Div> = groups
            .iter()
            .map(|(group, details)| {
                let title = div()
                    .h_flex()
                    .gap(px(7.))
                    .child(groups::picture(*group, details, px(20.), cx))
                    .child(div().min_w_0().child(details.name.clone()));
                let whose = format!(" for {}", details.name);
                let group = (*group, details);
                access_row(
                    &self.network,
                    title,
                    group,
                    (id, name),
                    &whose,
                    can_change,
                    cx,
                )
            })
            .collect();
        div()
            .id("access")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pb(px(20.))
            .child(section("Access", cx).pt_3())
            .children(rows)
            .child(div().border_b_1().border_color(colours.line))
    }

    fn menu(
        &self,
        id: McpServerId,
        server: &McpServer,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let page = cx.entity();
        let network = self.network.clone();
        let server = server.clone();
        more("more-server", server.name.clone(), cx).dropdown_menu(move |menu, _, cx| {
            let has_address = matches!(server.kind, McpServerKind::Http { .. });
            let status = network.read(cx).mcp_status(id);
            let is_invalid =
                status.is_some_and(|status| matches!(status.state, ServerState::Invalid(_)));
            let has_client = client_of(&server).is_some();
            let match_groups = status.and_then(|status| status.person.as_ref());
            let match_groups = match_groups.and_then(|person| person.match_groups.clone());
            let match_groups = match_groups.filter(|page| can_open(page));
            let match_label = format!("Match groups in {}", server.name);
            let signed_out = status.and_then(signed_in).map(matches_lost);
            let page = page.clone();
            let change = page.clone();
            let rename = network.clone();
            let delete = (network.clone(), server.name.clone());
            let replace = (page.clone(), server.name.clone());
            menu.when(has_address && !is_invalid, |menu| {
                menu.item(sign_in_again(page, id))
            })
            .when_some(match_groups, |menu, address| {
                menu.item(
                    PopupMenuItem::new(match_label)
                        .on_click(move |_, _, cx| cx.open_url(&address)),
                )
            })
            .when(has_client && !is_invalid, |menu| {
                menu.item(
                    PopupMenuItem::new("Change client ID").on_click(after_menu(
                        move |window, cx| {
                            let wanted = Wanted::OtherClient;
                            change.update(cx, |page, cx| page.sign_in(id, wanted, window, cx));
                        },
                    )),
                )
            })
            .when(has_address, |menu| {
                menu.item(
                    PopupMenuItem::new("Replace address").on_click(after_menu(
                        move |window, cx| {
                            let (page, name) = replace.clone();
                            AddressForm::open(page, id, name, window, cx);
                        },
                    )),
                )
            })
            .item(PopupMenuItem::new("Rename").on_click(after_menu(move |window, cx| {
                let network = rename.clone();
                let renamed = Renamed {
                    id: SettingId::McpServer(id),
                    name: |server: &mut McpServer| &mut server.name,
                };
                let servers = network.read(cx).mcp_servers();
                let check = move |name: &str| check_name(name, &servers, Some(id));
                NameForm::rename("Rename server", network, renamed, check, window, cx);
            })))
            .item(
                PopupMenuItem::new("Delete")
                    .danger()
                    .on_click(after_menu(move |window, cx| {
                        let (network, name) = delete.clone();
                        let consequence = match signed_out {
                            Some(lost) => format!(
                                "Its login and the rules for its tools are deleted too. This also signs Mycelium Runtime out of {name}.{lost} This cannot be undone."
                            ),
                            None => "Its login and the rules for its tools are deleted too. This cannot be undone.".to_owned(),
                        };
                        confirm_delete(&name, consequence, window, cx, move |cx| {
                            network.update(cx, |network, cx| network.remove_mcp_server(id, cx));
                        });
                    })),
            )
        })
    }

    fn router_menu(
        &self,
        id: McpServerId,
        server: &McpServer,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let page = cx.entity();
        let network = self.network.clone();
        let name = server.name.clone();
        more("more-server", name.clone(), cx).dropdown_menu(move |menu, _, cx| {
            let status = network.read(cx).mcp_status(id);
            let is_invalid =
                status.is_some_and(|status| matches!(status.state, ServerState::Invalid(_)));
            let replace = (page.clone(), name.clone());
            let remove = (network.clone(), name.clone());
            menu.when(!is_invalid, |menu| {
                menu.item(sign_in_again(page.clone(), id).icon(icon(icons::KEY)))
            })
            .item(
                PopupMenuItem::new("Change address")
                    .icon(icon(icons::EDIT))
                    .on_click(after_menu(move |window, cx| {
                        let (page, name) = replace.clone();
                        AddressForm::open(page, id, name, window, cx);
                    })),
            )
            .item(
                PopupMenuItem::new("Remove")
                    .icon(icon(icons::REMOVE))
                    .danger()
                    .on_click(after_menu(move |window, cx| {
                        let (network, name) = remove.clone();
                        let consequence = match network.read(cx).accounts_of(id) {
                            0 => "Agents can no longer use it.".to_owned(),
                            1 => "Agents lose its account, and each group’s access to it is deleted. The account and its login stay on the router.".to_owned(),
                            count => format!("Agents lose its {count} accounts, and each group’s access to them is deleted. The accounts and their logins stay on the router."),
                        };
                        let title = format!("Remove {name}?");
                        confirm(title, consequence, "Remove", window, cx, move |_, cx| {
                            network.update(cx, |network, cx| network.remove_mcp_server(id, cx));
                        });
                    })),
            )
        })
    }
}

impl Render for McpPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let known = self.known(cx);
        if let Some(wanted) = self.wanted.take_if(|wanted| known.contains(wanted)) {
            self.shown = Shown::Server(wanted);
            self.last_calls.remove(&wanted);
        }

        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let is_read = network.is_read();
        let deleted = self.wanted.filter(|_| is_read);
        let deleted = deleted.map(|_| banner("deleted", "The server you opened was deleted", cx));
        let shown = self.selected(cx);
        let mut internal = network.internal_servers().into_iter();
        let internal = internal.find(|(id, _)| shown == Some(*id));
        let account = shown.and_then(|id| network.router_account(id));
        let account = account.and_then(|status| Some((status.account.clone()?, status.clone())));
        let list = self.list(shown, can_change, window, cx);
        let details = match self.server(cx) {
            _ if self.shown == Shown::Calls => Some(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.calls.clone())
                    .into_any_element(),
            ),
            Some((id, server)) => {
                self.read_last_call(id, cx);
                cx.defer_in(window, Self::sign_in_if_needed);
                let details = self.details(id, &server, can_change, cx);
                Some(details.into_any_element())
            }
            None if account.is_some() => account.map(|(account, status)| {
                self.read_last_call(status.server, cx);
                let details = self.account_details(&status, &account, can_change, cx);
                details.into_any_element()
            }),
            None if internal.is_some() => internal.map(|(id, name)| {
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(header(name.clone(), cx))
                    .child(self.access(id, &name, can_change, cx))
                    .into_any_element()
            }),
            None => is_read.then(|| {
                div()
                    .p(px(20.))
                    .text_color(colours.muted)
                    .child("There are no MCP servers yet")
                    .into_any_element()
            }),
        };
        div().v_flex().size_full().children(deleted).child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(list)
                .children(details),
        )
    }
}

/// A server that has told its tools worked before.
pub fn state_of(status: &ServerStatus, cx: &App) -> (&'static [u8], Hsla, &'static str) {
    let colours = *palette(cx);
    match &status.state {
        ServerState::Connecting => (icons::REFRESH, colours.muted, "Connecting"),
        ServerState::Ready | ServerState::NeedsPermissions { .. } => {
            (icons::CHECK, colours.good, CONNECTED)
        }
        ServerState::NeedsLogin if status.tools.is_empty() => {
            (icons::WARNING, colours.bad, "Not signed in")
        }
        ServerState::NeedsLogin => (icons::WARNING, colours.bad, "Login expired"),
        ServerState::PrivateAddress { .. } => (icons::WARNING, colours.bad, "Not connected"),
        ServerState::Unreachable(_) => (icons::WARNING, colours.bad, "Can't be reached"),
        ServerState::Invalid(_) => (icons::WARNING, colours.bad, "Doesn't work"),
    }
}

/// The state of an account of a router at this time. `None` while the router is not
/// connected, as nothing is then known about its accounts.
pub fn state_of_account(
    status: &ServerStatus,
    now: &ZonedDateTime,
    cx: &App,
) -> Option<(&'static [u8], Hsla, SharedString)> {
    let account = status.account.as_ref()?;
    if !is_connected(&status.state) {
        return None;
    }

    let colours = *palette(cx);
    let now = now.timestamp().as_millisecond();
    let ends = account.expires_at;
    let ends = ends.map(|at| i64::try_from(at.0).unwrap_or(i64::MAX));
    let has_ended = ends.is_some_and(|ends| ends <= now);
    if account.state == AccountState::NeedsLogin || has_ended {
        return Some((icons::WARNING, colours.bad, "Not signed in".into()));
    }

    let soon = ends.filter(|ends| ends.saturating_sub(now) <= WARNED_BEFORE_MS);
    let soon = soon.and_then(|ends| jiff::Timestamp::from_millisecond(ends).ok());
    Some(match soon {
        Some(ends) => {
            let day = ends.to_zoned_datetime(TimeZone::UTC).strftime("%-d %b %Y");
            let text = format!("Token expires {day} UTC").into();
            (icons::WARNING, colours.warning, text)
        }
        None => (icons::CHECK, colours.good, CONNECTED.into()),
    })
}

pub fn is_connected(state: &ServerState) -> bool {
    matches!(
        state,
        ServerState::Ready | ServerState::NeedsPermissions { .. }
    )
}

/// Whether chats are signed in, as far as the state of the server tells.
fn login_of(status: &ServerStatus) -> Option<&'static str> {
    match status.state {
        ServerState::Ready | ServerState::NeedsPermissions { .. } => Some("Signed in"),
        ServerState::NeedsLogin if status.tools.is_empty() => Some("Not signed in"),
        ServerState::NeedsLogin => Some("Login expired"),
        _ => status.signed_in_for.map(|_| "Signed in"),
    }
}

/// One line of a text that a router gave, without anything that could hide or reorder
/// a part of it.
pub fn one_line(text: &str) -> String {
    let spaced = text
        .chars()
        .map(|it| if it.is_whitespace() { ' ' } else { it });
    let kept: String = spaced
        .filter(|it| {
            let is_format = matches!(
                it,
                '\u{ad}'
                    | '\u{34f}'
                    | '\u{600}'..='\u{605}'
                    | '\u{61c}'
                    | '\u{6dd}'
                    | '\u{70f}'
                    | '\u{890}'..='\u{891}'
                    | '\u{8e2}'
                    | '\u{180b}'..='\u{180f}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{fe00}'..='\u{fe0f}'
                    | '\u{feff}'
                    | '\u{fff9}'..='\u{fffb}'
                    | '\u{110bd}'
                    | '\u{110cd}'
                    | '\u{13430}'..='\u{1343f}'
                    | '\u{1bca0}'..='\u{1bca3}'
                    | '\u{1d173}'..='\u{1d17a}'
                    | '\u{e0000}'..='\u{e007f}'
                    | '\u{e0100}'..='\u{e01ef}'
            );
            !it.is_control() && !is_format
        })
        .collect();
    kept.trim().to_owned()
}

/// The name to show for an account, in one line.
pub fn account_name(account: &AccountStatus) -> String {
    let mut names = [&account.name, &account.service]
        .into_iter()
        .map(|name| one_line(name));
    let name = names.find(|name| !name.is_empty());
    name.unwrap_or_else(|| "Account".to_owned())
}

fn list_state(
    (picture, colour, text): (&'static [u8], Hsla, SharedString),
) -> impl IntoElement + use<> {
    let shown = div().child(icon(picture).size_4().flex_none().text_color(colour));
    spoken(shown, "state", Role::Image, text)
}

fn shown_state(
    (picture, colour, text): (&'static [u8], Hsla, SharedString),
) -> impl IntoElement + use<> {
    let shown = div()
        .h_flex()
        .flex_none()
        .gap(px(7.))
        .text_color(colour)
        .child(icon(picture).size_4())
        .child(text.clone());
    spoken(shown, "server-state", Role::Status, text)
}

/// The web page of a router, if it may be opened.
fn openable_page(status: &ServerStatus) -> Option<String> {
    let router = status.router.as_ref()?;
    can_open(&router.page).then(|| router.page.clone())
}

fn open_router_button(page: String, cx: &App) -> Button {
    quiet_button("open-router", "Open router", cx)
        .icon(icon(icons::OPEN))
        .on_click(move |_, _, cx| cx.open_url(&page))
}

fn sign_in_again(page: Entity<McpPage>, id: McpServerId) -> PopupMenuItem {
    PopupMenuItem::new("Sign in again").on_click(after_menu(move |window, cx| {
        page.update(cx, |page, cx| page.sign_in(id, Wanted::Login, window, cx));
    }))
}

fn facts_row() -> Div {
    let row = div().flex().flex_wrap().flex_none().gap_4();
    row.px(px(20.)).pt_1().pb(px(6.))
}

/// A fact that goes on in the next line, and is never cut off.
fn fact(label: &'static str, value: String, cx: &App) -> impl IntoElement + use<> {
    let name = SharedString::from(format!("{label}: {value}"));
    field(label, div().child(value), cx)
        .id(label)
        .test_support()
        .role(Role::Group)
        .aria_label(name)
        .flex_basis(px(0.))
        .flex_grow(1.)
        .min_w(px(100.))
}

fn without_scheme(address: String) -> String {
    let short = address.strip_prefix("https://");
    short.map(ToOwned::to_owned).unwrap_or(address)
}

fn warning(name: &str, status: &ServerStatus) -> Option<String> {
    match &status.state {
        ServerState::NeedsLogin if status.tools.is_empty() => {
            Some(format!("Chats can't use {name} until you sign in."))
        }
        ServerState::NeedsLogin => Some(format!("Chats can't use {name} until you sign in again.")),
        ServerState::PrivateAddress { host } => Some(format!(
            "Chats can't use {name}: {host} is on a private network."
        )),
        ServerState::Unreachable(reason) | ServerState::Invalid(reason) => {
            Some(format!("Chats can't use {name}: {reason}"))
        }
        _ => None,
    }
}

/// Said in place of a sign-in on a machine that may not change settings.
fn sign_in_elsewhere(names: Vec<String>) -> String {
    if names.is_empty() {
        return "Only machines that can change settings can sign in, and none can be reached now."
            .to_owned();
    }

    format!(
        "Sign in on {}, which can change settings.",
        names.join(" or ")
    )
}

/// The dialog in which an address was typed.
enum TypedIn {
    New(Entity<ServerForm>),
    Replaced(Entity<AddressForm>),
}

/// Asks before Runtime connects to an address on a private network.
struct PrivateAddress {
    page: Entity<McpPage>,
    server: McpServerId,
    host: String,
}

impl PrivateAddress {
    fn open(
        page: Entity<McpPage>,
        server: McpServerId,
        host: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = cx.new(|_| Self { page, server, host });
        let submit = view.clone();
        DialogTitle::from("Connect to a private network?")
            .form()
            .open(
                view,
                move |window, cx| submit.update(cx, |this, cx| this.connect(window, cx)),
                window,
                cx,
            );
    }

    fn connect(&self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        window.close_dialog(cx);
        let server = self.server;
        let asked = ServerState::PrivateAddress {
            host: self.host.clone(),
        };
        self.page.update(cx, |page, cx| {
            let status = page.network.read(cx).mcp_status(server);
            if status.is_some_and(|status| status.state == asked) {
                page.network
                    .update(cx, |network, cx| network.allow_private_address(server, cx));
            }

            cx.notify();
        });
    }

    fn back(&self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        window.close_dialog(cx);
        let server = self.server;
        self.page
            .update(cx, |page, cx| page.change_address(server, window, cx));
    }
}

impl Render for PrivateAddress {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let network = self.page.read(cx).network.read(cx);
        let mut machines = network.machines_with(MachineRole::ControlPlane);
        if machines.is_empty() {
            machines.push("this machine".to_owned());
        }

        let host = &self.host;
        let text = format!(
            "{host} is on a private network. Runtime will send requests to it from {}. If the address is wrong, they reach another device on that network.",
            all_of(&machines)
        );
        let back = quiet_button("back", "Back", cx)
            .on_click(cx.listener(|this, _, window, cx| this.back(window, cx)));
        let connect = main_button("connect-private", "Connect", cx)
            .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(
                div()
                    .id("private-address")
                    .test_support()
                    .role(Role::Alert)
                    .aria_label(SharedString::from(text.clone()))
                    .child(text),
            )
            .child(footer().mt(px(2.)).child(back).child(connect))
    }
}

/// Whether another server than `server` has this name already.
fn check_name(
    name: &str,
    servers: &[(McpServerId, McpServer)],
    server: Option<McpServerId>,
) -> Option<SharedString> {
    let name = name.to_lowercase();
    let mut others = servers.iter().filter(|(id, _)| Some(*id) != server);
    let (_, taken) = others.find(|(_, other)| other.name.to_lowercase() == name)?;
    let taken = &taken.name;
    Some(format!("There is already a server called {taken}. Enter another name").into())
}

fn check_address(address: &str) -> Option<SharedString> {
    let mut schemes = ["https://", "http://"].iter();
    let is_web = schemes.any(|scheme| address.starts_with(scheme) && address != *scheme);
    (!is_web).then(|| "Enter an address that starts with https:// or http://".into())
}

/// Gives a server another address, and forgets its login.
struct AddressForm {
    page: Entity<McpPage>,
    server: McpServerId,
    name: String,
    address: Entity<InputState>,
    error: Option<SharedString>,
}

impl AddressForm {
    fn open(
        page: Entity<McpPage>,
        server: McpServerId,
        name: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = cx.new(|cx| Self {
            page,
            server,
            name,
            address: cx.new(|cx| InputState::new(window, cx)),
            error: None,
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let title = format!("Replace the address of {}", view.read(cx).name);
        let submit = view.clone();
        DialogTitle::from(title).form().open(
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            window,
            cx,
        );
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        let address = self.address.read(cx).value().trim().to_owned();
        self.error = check_address(&address);
        if self.error.is_some() {
            cx.notify();
            return;
        }

        window.close_dialog(cx);
        let form = cx.entity();
        let (server, address) = (self.server, Secret::new(address));
        self.page.update(cx, |page, cx| {
            page.show(Shown::Server(server), cx);
            page.typed_in = Some((server, TypedIn::Replaced(form)));
            page.network.update(cx, |network, cx| {
                network.replace_mcp_address(server, address, cx);
            });
        });
    }
}

impl Render for AddressForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let network = self.page.read(cx).network.read(cx);
        let person = network.mcp_status(self.server).and_then(signed_in);
        let mut consequence = match person {
            Some(person) => format!(
                "This signs Mycelium Runtime out of {}, and removes its token and headers.{} What each group may use stays the same.",
                self.name,
                matches_lost(person)
            ),
            None => format!(
                "This signs {} out, and removes its token and headers. What each group may use stays the same.",
                self.name
            ),
        };
        let groups = network.groups();
        let mut groups = groups.iter();
        if groups.any(|(_, group)| group.server_rule(self.server) != Rule::Deny) {
            consequence.push_str(" This also applies to every tool at the new address.");
        }

        let replace = main_button("replace", "Replace address", cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(text_field(
                "New address",
                &self.address,
                self.error.as_ref(),
                cx,
            ))
            .child(spoken(
                div().child(consequence.clone()),
                "consequence",
                Role::Note,
                consequence,
            ))
            .child(dialog_footer(replace, cx))
    }
}

/// Adds a server at an address.
struct ServerForm {
    page: Entity<McpPage>,
    network: Entity<Network>,
    name: Entity<InputState>,
    address: Entity<InputState>,
    name_error: Option<SharedString>,
    address_error: Option<SharedString>,
    rules: BTreeMap<Option<GroupId>, Rule>,
}

impl ServerForm {
    fn open(page: Entity<McpPage>, network: Entity<Network>, window: &mut Window, cx: &mut App) {
        let view = cx.new(|cx| Self {
            page,
            network,
            name: cx.new(|cx| InputState::new(window, cx)),
            address: cx.new(|cx| InputState::new(window, cx)),
            name_error: None,
            address_error: None,
            rules: BTreeMap::new(),
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let submit = view.clone();
        DialogTitle::from("Add an MCP server").form().open(
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            window,
            cx,
        );
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        let typed = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let (name, address) = (typed(&self.name), typed(&self.address));
        let servers = self.network.read(cx).mcp_servers();
        self.name_error = if name.is_empty() {
            Some("Enter a name".into())
        } else {
            check_name(&name, &servers, None)
        };
        self.address_error = check_address(&address);
        if self.name_error.is_some() || self.address_error.is_some() {
            cx.notify();
            return;
        }

        let id = McpServerId::generate();
        let new = NewMcpServer {
            id,
            server: McpServer {
                name,
                kind: McpServerKind::Http {
                    allow_private_addresses: false,
                    client_id: None,
                    mentions: false,
                },
            },
            secrets: McpSecrets {
                address: Some(Secret::new(address)),
                ..McpSecrets::default()
            },
            rules: self.rules.clone(),
        };
        self.network
            .update(cx, |network, cx| network.add_mcp_server(new, cx));
        window.close_dialog(cx);
        let form = cx.entity();
        self.page.update(cx, |page, cx| {
            page.show(Shown::Server(id), cx);
            page.typed_in = Some((id, TypedIn::New(form)));
        });
    }
}

impl Render for ServerForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let groups = self.network.read(cx).groups();
        let rows: Vec<Div> = groups
            .iter()
            .map(|(id, group)| {
                let id = *id;
                let rule = self.rules.get(&id).copied().unwrap_or(Rule::Deny);
                let form = cx.entity();
                let key = id.map_or_else(|| "none".to_owned(), |id| id.to_string());
                let choose = move |rule: Rule, _: &mut Window, cx: &mut App| {
                    form.update(cx, |form, cx| {
                        form.rules.insert(id, rule);
                        cx.notify();
                    });
                };
                let label = format!("Every tool for {}", group.name);
                let select = rule_select(format!("all-{key}"), label, rule, true, cx, choose);
                row(cx)
                    .child(
                        div()
                            .h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(7.))
                            .child(groups::picture(id, group, px(20.), cx))
                            .child(div().truncate().child(group.name.clone())),
                    )
                    .child(
                        div()
                            .w(ui_appearance::text(px(160.), cx))
                            .flex_none()
                            .py(px(5.))
                            .child(select),
                    )
            })
            .collect();
        let rules = div()
            .id("rules")
            .mx(px(-20.))
            .max_h(px(260.))
            .overflow_y_scroll()
            .children(rows)
            .child(div().border_b_1().border_color(colours.line));
        let onward = main_button("continue", "Continue", cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(text_field("Name", &self.name, self.name_error.as_ref(), cx))
            .child(text_field(
                "Address",
                &self.address,
                self.address_error.as_ref(),
                cx,
            ))
            .child(field("Every tool, for each group", rules, cx))
            .child(dialog_footer(onward, cx))
    }
}
