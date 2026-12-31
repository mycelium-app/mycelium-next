//! The window: the pages beside each other, or what must happen first.

use std::str::FromStr;

use anyhow::Context as _;
use gpui_kit::{
    component::{
        StyledExt, TitleBar, WindowExt, button::Button, spinner::Spinner, tooltip::Tooltip,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_client::{Lost, Remedy, instance::Instance};
use runtime_protocol::{
    account::Login,
    id::{GitToolId, McpServerId, PolicyId},
};
use ui_appearance::{
    AppearanceForm, failure_notice, focus_line_inside, main_button, palette, quiet_button,
};

use crate::{
    accounts::AccountsPage,
    backup::BackupPage,
    first_run::{FirstRun, question, welcome},
    groups::{GroupsPage, OpenServer},
    harnesses::HarnessesPage,
    icons::{self, icon},
    machines::MachinesPage,
    mcp::{McpPage, Shown},
    network::{Link, Network, Refused},
    notifications::NotificationsPage,
    policies::PoliciesPage,
    routes::RoutesPage,
    sign_in::SignIn,
    theme,
    tools::ToolsPage,
    widgets::{banner, header, is_narrow},
};

/// The width of the names of the pages, or of their pictures alone.
pub fn side_width(window: &Window) -> Pixels {
    if is_narrow(window) { px(48.) } else { px(172.) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Network,
    Accounts,
    Groups,
    Policies,
    Routes,
    Harnesses,
    Mcp,
    Tools,
    Backup,
    Notifications,
    Appearance,
}

impl Page {
    const ALL: [Self; 11] = [
        Self::Network,
        Self::Accounts,
        Self::Groups,
        Self::Policies,
        Self::Routes,
        Self::Harnesses,
        Self::Mcp,
        Self::Tools,
        Self::Backup,
        Self::Notifications,
        Self::Appearance,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Network => "Network",
            Self::Accounts => "Accounts",
            Self::Groups => "Groups",
            Self::Policies => "Policies",
            Self::Routes => "Routes",
            Self::Harnesses => "Harnesses",
            Self::Mcp => "MCP",
            Self::Tools => "Tools",
            Self::Backup => "Backup",
            Self::Notifications => "Notifications",
            Self::Appearance => "Appearance",
        }
    }

    fn picture(self) -> &'static [u8] {
        match self {
            Self::Network => icons::NETWORK,
            Self::Accounts => icons::ACCOUNTS,
            Self::Groups => icons::GROUPS,
            Self::Policies => icons::POLICIES,
            Self::Routes => icons::ROUTES,
            Self::Harnesses => icons::HARNESSES,
            Self::Mcp => icons::MCP,
            Self::Tools => icons::TOOLS,
            Self::Backup => icons::BACKUP,
            Self::Notifications => icons::NOTIFICATIONS,
            Self::Appearance => icons::APPEARANCE,
        }
    }
}

/// What the app shows first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    Page(Page),
    /// One policy, on the page of all of them.
    Policy(PolicyId),
    /// One MCP server, on the page of all of them.
    McpServer(McpServerId),
    /// One tool, on the page of all of them.
    Tool(GitToolId),
    /// The sign-in to one login, over the accounts.
    SignIn(Login),
}

impl Start {
    /// The arguments are the name of a page, `policies`, `mcp` or `tools` and the ID of
    /// one, or `sign-in` and a login as JSON.
    pub fn from_arguments(arguments: &[String]) -> anyhow::Result<Self> {
        match arguments {
            [] => Ok(Self::Page(Page::default())),
            [page] => Ok(Self::Page(page.parse()?)),
            [page, policy] if page == "policies" => {
                let policy = policy.parse::<PolicyId>().with_context(|| {
                    format!("{policy} is not the ID of a policy. Give an ID after policies, or nothing to see all of them")
                })?;
                Ok(Self::Policy(policy))
            }
            [page, server] if page == "mcp" => {
                let server = server.parse::<McpServerId>().with_context(|| {
                    format!("{server} is not the ID of an MCP server. Give an ID after mcp, or nothing to see all of them")
                })?;
                Ok(Self::McpServer(server))
            }
            [page, tool] if page == "tools" => {
                let tool = tool.parse::<GitToolId>().with_context(|| {
                    format!("{tool} is not the ID of a tool. Give an ID after tools, or nothing to see all of them")
                })?;
                Ok(Self::Tool(tool))
            }
            [action, login] if action == "sign-in" => {
                let login = serde_json::from_str(login).context("This is not a login")?;
                Ok(Self::SignIn(login))
            }
            _ => anyhow::bail!(
                "Give the name of a page, policies, mcp or tools and the ID of one, or sign-in and a login"
            ),
        }
    }
}

impl FromStr for Page {
    type Err = anyhow::Error;

    /// Its name in lower case.
    fn from_str(text: &str) -> anyhow::Result<Self> {
        let mut pages = Self::ALL.into_iter();
        let page = pages.find(|page| page.name().to_lowercase() == text);
        page.ok_or_else(|| {
            let names = Self::ALL.map(|page| page.name().to_lowercase());
            anyhow::anyhow!("There is no page {text}. Choose {}", names.join(", "))
        })
    }
}

pub struct SettingsWindow {
    network: Entity<Network>,
    page: Page,
    /// Opens once Runtime can be asked for it.
    sign_in: Option<Login>,
    first_run: Entity<FirstRun>,
    machines: Entity<MachinesPage>,
    accounts: Entity<AccountsPage>,
    groups: Entity<GroupsPage>,
    policies: Entity<PoliciesPage>,
    routes: Entity<RoutesPage>,
    harnesses: Entity<HarnessesPage>,
    mcp: Entity<McpPage>,
    tools: Entity<ToolsPage>,
    backup: Entity<BackupPage>,
    notifications: Entity<NotificationsPage>,
}

impl SettingsWindow {
    pub fn new(
        network: Entity<Network>,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_in(&network, window, |this, _, window, cx| {
            this.open_sign_in(window, cx);
            cx.notify();
        })
        .detach();
        cx.subscribe_in(
            &network,
            window,
            |_, network, refused: &Refused, window, cx| {
                let network = network.downgrade();
                let again = refused.again.clone();
                let (title, message) = (refused.title.clone(), refused.message.clone());
                let notification = failure_notice(title, message).autohide(false);
                let notification = match again {
                    None => notification,
                    Some(again) => notification.action(move |_, _, cx| {
                        let (network, again) = (network.clone(), again.clone());
                        quiet_button("try-again", "Try again", cx).on_click(cx.listener(
                            move |notification, _, window, cx| {
                                let _ = network.update(cx, |network, cx| {
                                    network.try_again(again.clone(), cx);
                                });
                                notification.dismiss(window, cx);
                            },
                        ))
                    }),
                };
                window.push_notification(notification, cx);
            },
        )
        .detach();
        let groups = cx.new(|cx| GroupsPage::new(network.clone(), cx));
        cx.subscribe(&groups, |this, _, open: &OpenServer, cx| {
            this.page = Page::Mcp;
            let shown = Shown::Server(open.0);
            this.mcp.update(cx, |mcp, cx| mcp.show(shown, cx));
            cx.notify();
        })
        .detach();
        Self {
            page,
            sign_in: None,
            first_run: cx.new(|cx| FirstRun::new(network.clone(), window, cx)),
            machines: cx.new(|cx| MachinesPage::new(network.clone(), cx)),
            accounts: cx.new(|cx| AccountsPage::new(network.clone(), cx)),
            groups,
            policies: cx.new(|cx| PoliciesPage::new(network.clone(), cx)),
            routes: cx.new(|cx| RoutesPage::new(network.clone(), cx)),
            harnesses: cx.new(|cx| HarnessesPage::new(network.clone(), window, cx)),
            mcp: cx.new(|cx| McpPage::new(network.clone(), cx)),
            tools: cx.new(|cx| ToolsPage::new(network.clone(), cx)),
            backup: cx.new(|cx| BackupPage::new(network.clone(), cx)),
            notifications: cx.new(|cx| NotificationsPage::new(network.clone(), cx)),
            network,
        }
    }

    /// Goes to a page, or to a policy, an MCP server, a tool or a sign-in as soon as Runtime
    /// has said what it knows. These four take the place of a dialog that is open.
    pub fn show(&mut self, start: Start, window: &mut Window, cx: &mut Context<Self>) {
        match start {
            Start::Page(page) => {
                self.page = page;
                self.policies
                    .update(cx, |policies, cx| policies.show(None, cx));
                self.mcp.update(cx, |mcp, cx| mcp.go_to(None, cx));
                self.tools.update(cx, |tools, cx| tools.go_to(None, cx));
            }
            Start::Policy(policy) => {
                self.page = Page::Policies;
                self.policies
                    .update(cx, |policies, cx| policies.show(Some(policy), cx));
                window.defer(cx, |window, cx| window.close_all_dialogs(cx));
            }
            Start::McpServer(server) => {
                self.page = Page::Mcp;
                self.mcp.update(cx, |mcp, cx| mcp.go_to(Some(server), cx));
                window.defer(cx, |window, cx| window.close_all_dialogs(cx));
            }
            Start::Tool(tool) => {
                self.page = Page::Tools;
                self.tools
                    .update(cx, |tools, cx| tools.go_to(Some(tool), cx));
                window.defer(cx, |window, cx| window.close_all_dialogs(cx));
            }
            Start::SignIn(login) => {
                self.page = Page::Accounts;
                self.sign_in = Some(login);
                self.open_sign_in(window, cx);
            }
        }

        cx.notify();
    }

    /// Shows what each later start of the app asks for.
    pub fn follow(&self, mut instance: Instance, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(arguments) = instance.started.recv().await {
                let start = match Start::from_arguments(&arguments) {
                    Ok(start) => start,
                    Err(error) => {
                        log::warn!("a second start of the app was not understood: {error}");
                        continue;
                    }
                };
                let shown = this.update_in(cx, |this, window, cx| {
                    window.activate_window();
                    this.show(start, window, cx);
                });
                if shown.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn open_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let network = self.network.read(cx);
        let is_ready = *network.link() == Link::Connected
            && network.machines().is_some()
            && !network.harnesses().is_empty();
        if !is_ready {
            return;
        }

        if let Some(login) = self.sign_in.take() {
            let network = self.network.clone();
            window.defer(cx, move |window, cx| {
                window.close_all_dialogs(cx);
                SignIn::open(network, login, window, cx);
            });
        }
    }

    fn remedy(&self, remedy: Remedy, cx: &App) -> Button {
        let network = self.network.clone();
        let label = match remedy {
            Remedy::Start => "Start Runtime",
            Remedy::Restart => "Restart Runtime",
        };
        main_button("bring-back", label, cx).on_click(move |_, _, cx| {
            network.update(cx, |network, cx| network.bring_back_runtime(remedy, cx));
        })
    }

    fn not_running(&self, lost: &Lost, cx: &App) -> AnyElement {
        let colours = *palette(cx);
        let (title, reason) = match lost.remedy {
            Some(Remedy::Start) => (
                "Runtime isn't running on this computer".to_owned(),
                Some(lost.reason.clone()),
            ),
            _ => (lost.reason.clone(), None),
        };
        let content = div()
            .v_flex()
            .items_center()
            .gap_4()
            .text_center()
            .child(question(title, cx))
            .children(reason.map(|reason| div().text_color(colours.muted).child(reason)))
            .children(lost.remedy.map(|remedy| self.remedy(remedy, cx)));
        welcome(content, cx).into_any_element()
    }

    /// What is wrong with the network as a whole, while its pages can be read.
    fn warning(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let network = self.network.read(cx);
        let lost = match network.link() {
            Link::Lost(lost) => Some(lost),
            Link::Connecting => {
                return Some(banner("connecting", "Connecting to Mycelium Runtime", cx));
            }
            Link::Connected => network.other_server(),
        };
        if let Some(lost) = lost {
            let remedy = lost.remedy.map(|remedy| self.remedy(remedy, cx));
            return Some(banner("runtime", lost.reason.clone(), cx).children(remedy));
        }

        if let Some(missing) = network.voting_stopped() {
            let text = format!(
                "Chats are paused and changes can't be saved. Bring {missing} back online."
            );
            return Some(banner("voting-stopped", text, cx));
        }

        let others = network.use_instead()?;
        let own = &network.this_machine()?.name;
        let text = format!(
            "Settings can't be changed from {own}. Use {}.",
            others.join(" or ")
        );
        Some(banner("read-only", text, cx))
    }

    fn pages(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let is_narrow = is_narrow(window);
        let entries = Page::ALL.map(|page| {
            let is_shown = page == self.page;
            let entry = div()
                .id(page.name())
                .test_support()
                .role(Role::Link)
                .aria_label(page.name())
                .aria_selected(is_shown)
                .focusable()
                .tab_index(0)
                .h_flex()
                .gap(px(10.))
                .h(ui_appearance::row(px(32.), cx))
                .rounded_md()
                .cursor_pointer()
                .text_color(colours.muted)
                .map(|this| {
                    if is_shown {
                        this.bg(colours.selected)
                            .text_color(colours.text)
                            .font_weight(FontWeight::SEMIBOLD)
                    } else {
                        this.hover(|style| style.bg(colours.hover))
                    }
                })
                .child(icon(page.picture()).size_4().flex_none())
                .map(|this| {
                    if is_narrow {
                        this.justify_center()
                            .tooltip(move |window, cx| Tooltip::new(page.name()).build(window, cx))
                    } else {
                        this.px(px(10.)).child(page.name())
                    }
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show(Start::Page(page), window, cx);
                }));
            focus_line_inside(entry, cx)
        });
        let shown = match self.page {
            Page::Network => self.machines.clone().into_any_element(),
            Page::Accounts => self.accounts.clone().into_any_element(),
            Page::Groups => self.groups.clone().into_any_element(),
            Page::Policies => self.policies.clone().into_any_element(),
            Page::Routes => self.routes.clone().into_any_element(),
            Page::Harnesses => self.harnesses.clone().into_any_element(),
            Page::Mcp => self.mcp.clone().into_any_element(),
            Page::Tools => self.tools.clone().into_any_element(),
            Page::Backup => self.backup.clone().into_any_element(),
            Page::Notifications => self.notifications.clone().into_any_element(),
            Page::Appearance => appearance(cx),
        };
        div()
            .flex()
            .size_full()
            .child(
                div()
                    .id("pages")
                    .role(Role::Navigation)
                    .aria_label("Main")
                    .v_flex()
                    .flex_none()
                    .gap(px(1.))
                    .w(side_width(window))
                    .h_full()
                    .py_2()
                    .px(if is_narrow { px(6.) } else { px(8.) })
                    .bg(colours.side)
                    .children(entries),
            )
            .child(
                div()
                    .id("page")
                    .role(Role::Main)
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .children(self.warning(cx))
                    .child(div().flex_1().min_h_0().child(shown)),
            )
            .into_any_element()
    }
}

fn appearance(cx: &App) -> AnyElement {
    let form = div().max_w(px(820.)).child(AppearanceForm::on_page());
    div()
        .v_flex()
        .size_full()
        .child(header("Appearance", cx))
        .child(
            div()
                .id("appearance")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(20.))
                .pb(px(20.))
                .child(form),
        )
        .into_any_element()
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let is_joined = network
            .machines()
            .is_some_and(|machines| !machines.is_empty());
        let is_known = network.machines().is_some();
        let content = match network.link() {
            _ if is_joined => self.pages(window, cx),
            Link::Lost(lost) => {
                let lost = lost.clone();
                self.not_running(&lost, cx)
            }
            Link::Connected if is_known => {
                let other = network.other_server().cloned();
                let other = other.map(|lost| {
                    let remedy = lost.remedy.map(|remedy| self.remedy(remedy, cx));
                    banner("runtime", lost.reason, cx).children(remedy)
                });
                div()
                    .v_flex()
                    .size_full()
                    .children(other)
                    .child(div().flex_1().min_h_0().child(self.first_run.clone()))
                    .into_any_element()
            }
            _ => welcome(
                div()
                    .id("connecting")
                    .test_support()
                    .role(Role::Status)
                    .aria_label("Connecting to Mycelium Runtime")
                    .h_flex()
                    .justify_center()
                    .gap_2()
                    .text_color(colours.muted)
                    .child(Spinner::new())
                    .child("Connecting to Mycelium Runtime"),
                cx,
            )
            .into_any_element(),
        };
        let title = is_joined.then(|| div().font_semibold().child("Mycelium Runtime"));
        div()
            .v_flex()
            .size_full()
            .bg(colours.background)
            .text_color(colours.text)
            .text_size(theme::text_size(cx))
            .child(TitleBar::new().children(title))
            .child(div().flex_1().min_h_0().child(content))
    }
}
