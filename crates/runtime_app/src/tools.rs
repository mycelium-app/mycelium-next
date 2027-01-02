//! The Git servers and OpenBao, and which groups may use them.

use std::rc::Rc;

use gpui_kit::{
    component::{
        StyledExt,
        menu::{DropdownMenu, PopupMenuItem},
    },
    *,
};
use jiff::ZonedDateTime;
use runtime_protocol::{
    bao::ToolStatus,
    git::ToolState,
    id::{GitToolId, Timestamp},
};
use ui_appearance::{
    confirm, icon_button, palette, spoken,
    times::{absolute, date_and_time, day, exact, has_passed},
};

use crate::{
    accounts::{NameForm, Named},
    icons::{self, icon},
    mcp::{fact, facts_row, list_state, one_line, shown_state, without_scheme},
    network::{Network, Tool, ToolId, naming_tool, without_tool},
    records::RecordsPage,
    tool_access::access_row,
    tool_actions::ToolAction,
    tool_form::{ToolForm, check_name, names_of_others},
    tool_rules::access_of_groups,
    widgets::{
        self, after_menu, banner, banner_button, header_with, list_entry, list_of, more, now, whole,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// The first one, until the person chooses.
    First,
    Tool(ToolId),
    Activity,
}

pub struct ToolsPage {
    network: Entity<Network>,
    activity: Entity<RecordsPage<ToolAction>>,
    shown: Shown,
    /// Shown as soon as it is known, unless something else is chosen first.
    wanted: Option<GitToolId>,
}

/// What the page says of a tool, whatever its kind.
struct Told<'a> {
    /// `None` until Runtime has said how it is doing.
    state: Option<&'a ToolState>,
    facts: Vec<(&'static str, Option<String>)>,
    missing_permission: Option<&'a str>,
}

impl<'a> Told<'a> {
    fn of(tool: &Tool, network: &'a Network) -> Self {
        let used = |at: Timestamp| exact(at.0, &now()) + " UTC";
        match tool {
            Tool::Git(id, tool) => {
                let status = network.git_status(*id);
                let account = status.and_then(|status| status.account.as_deref());
                let expires = status.and_then(|status| status.expires_at);
                let last = status.and_then(|status| status.last_used_at);
                Self {
                    state: status.map(|status| &status.state),
                    facts: vec![
                        ("Address", Some(without_scheme(tool.address.clone()))),
                        ("Account", account.map(one_line)),
                        ("Token expires", expires.map(|at| expiry(at, &now()))),
                        ("Last used", last.map(used)),
                    ],
                    missing_permission: status
                        .and_then(|status| status.missing_permission.as_deref()),
                }
            }
            Tool::Bao(id, tool) => {
                let status = network.bao_status(*id);
                let policies = status.map(|status| status.policies.join(", "));
                let policies = policies.filter(|policies| !policies.is_empty());
                let last = status.and_then(|status| status.last_used_at);
                Self {
                    state: status.map(|status| &status.state),
                    facts: vec![
                        ("Address", Some(without_scheme(tool.address.clone()))),
                        ("Policies", policies.as_deref().map(one_line)),
                        (
                            "Token",
                            status.and_then(|status| age_of_token(status, &now())),
                        ),
                        ("Last used", last.map(used)),
                    ],
                    missing_permission: None,
                }
            }
        }
    }
}

impl ToolsPage {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |_, _, cx| cx.notify()).detach();
        Self {
            activity: cx.new(|cx| RecordsPage::new(network.clone(), cx)),
            network,
            shown: Shown::First,
            wanted: None,
        }
    }

    pub fn show(&mut self, shown: Shown, cx: &mut Context<Self>) {
        self.shown = shown;
        self.wanted = None;
        match shown {
            Shown::Activity => self.activity.update(cx, RecordsPage::read),
            Shown::First | Shown::Tool(_) => self.network.update(cx, Network::read_tools),
        }

        cx.notify();
    }

    /// Goes to one tool, or stays at what is shown.
    pub fn go_to(&mut self, tool: Option<GitToolId>, cx: &mut Context<Self>) {
        if tool.is_some() {
            self.show(Shown::First, cx);
        }

        self.wanted = tool;
        cx.notify();
    }

    fn list(
        &self,
        tools: &[(String, Tool)],
        shown: Option<ToolId>,
        can_change: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let network = self.network.read(cx);
        let mut entries = Vec::new();
        for (name, tool) in tools {
            let id = tool.id();
            let state = Told::of(tool, network).state;
            let state = state.map(|state| state_of(state, cx));
            let key = match id {
                ToolId::Git(id) => format!("tool-{id}"),
                ToolId::Bao(id) => format!("tool-{id}"),
            };
            entries.push(
                list_entry(key, name.clone(), shown == Some(id), cx)
                    .gap_2()
                    .child(whole("name", name.clone()))
                    .children(state.map(list_state))
                    .on_click(cx.listener(move |this, _, _, cx| this.show(Shown::Tool(id), cx))),
            );
        }

        let shows_activity = self.shown == Shown::Activity;
        entries.push(
            list_entry("activity", "Activity", shows_activity, cx)
                .gap_2()
                .mt(px(8.))
                .child(icon(icons::BACKUP).size_4().flex_none())
                .child(whole("name", "Activity"))
                .on_click(cx.listener(|this, _, _, cx| this.show(Shown::Activity, cx))),
        );
        let add = can_change.then(|| {
            icon_button("add", icons::ADD, "Add a tool", cx).on_click(cx.listener(
                |this, _, window, cx| {
                    ToolForm::add(cx.entity(), this.network.clone(), window, cx);
                },
            ))
        });
        list_of("Tools", add, entries, window, cx)
    }

    fn details(
        &self,
        (name, tool): &(String, Tool),
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let Told {
            state,
            facts,
            missing_permission,
        } = Told::of(tool, self.network.read(cx));
        let warning = state.and_then(|state| {
            let text = warning(name, state)?;
            let needs_token = matches!(state, ToolState::NoToken | ToolState::LoginExpired);
            let tool = tool.clone();
            let sign_in = (needs_token && can_change).then(|| {
                banner_button("sign-in", "Sign in", cx).on_click(cx.listener(
                    move |this, _, window, cx| {
                        let network = this.network.clone();
                        ToolForm::replace_token(cx.entity(), network, &tool, window, cx);
                    },
                ))
            });
            Some(banner("tool-warning", text, cx).children(sign_in))
        });
        let state = state.map(|state| shown_state(state_of(state, cx)));
        let missing = missing_permission.map(|permission| {
            let text = format!(
                "Repositories can't be listed. The token needs the permission {}.",
                one_line(permission)
            );
            let shown = widgets::state(icons::WARNING, colours.warning, text.clone());
            let shown = shown.flex_none().px(px(20.)).py_2();
            spoken(shown, "missing-permission", Role::Note, text)
        });
        let facts = facts
            .into_iter()
            .filter_map(|(label, value)| Some(fact(label, value?, cx)));
        let facts = facts_row().children(facts);
        let menu = can_change.then(|| self.menu(name, tool, cx));
        let access = access_of_groups(&self.network, cx, |group, details, title| {
            let whose = format!(" for {}", details.name);
            access_row(
                &self.network,
                title,
                (group, details),
                (name, tool),
                &whose,
                can_change,
                cx,
            )
        });
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(warning)
            .child(
                header_with(name.clone(), None::<Div>, cx)
                    .children(state)
                    .children(menu),
            )
            .child(facts)
            .children(missing)
            .child(access)
    }

    fn menu(&self, name: &str, tool: &Tool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let page = cx.entity();
        let network = self.network.clone();
        let (name, tool, id) = (name.to_owned(), tool.clone(), tool.id());
        more("more-tool", name.clone(), cx).dropdown_menu(move |menu, _, _| {
            let replace = (page.clone(), network.clone(), tool.clone());
            let rename = network.clone();
            let remove = (network.clone(), name.clone());
            menu.item(
                PopupMenuItem::new("Replace token")
                    .icon(icon(icons::KEY))
                    .on_click(after_menu(move |window, cx| {
                        let (page, network, tool) = replace.clone();
                        ToolForm::replace_token(page, network, &tool, window, cx);
                    })),
            )
            .item(
                PopupMenuItem::new("Rename")
                    .icon(icon(icons::EDIT))
                    .on_click(after_menu(move |window, cx| {
                        rename_tool(rename.clone(), id, window, cx);
                    })),
            )
            .item(
                PopupMenuItem::new("Remove")
                    .icon(icon(icons::REMOVE))
                    .danger()
                    .on_click(after_menu(move |window, cx| {
                        let (network, name) = remove.clone();
                        let title = format!("Remove {name}?");
                        let consequence = "Chats can no longer use it. Its token and each group’s access to it are deleted.";
                        confirm(title, consequence, "Remove", window, cx, move |_, cx| {
                            network.update(cx, |network, cx| {
                                network.save(move |it| Some(without_tool(it, id)), cx);
                            });
                        });
                    })),
            )
        })
    }
}

fn rename_tool(network: Entity<Network>, id: ToolId, window: &mut Window, cx: &mut App) {
    let named = Named {
        read: Rc::new(move |network| {
            let (name, tool) = network.tool(id)?;
            let given = match tool {
                Tool::Git(id, _) => network.git_tool_names().0.remove(&id),
                Tool::Bao(..) => None,
            };
            Some(given.unwrap_or(name))
        }),
        edit: Rc::new(move |name| naming_tool(id, name)),
    };
    let others = names_of_others(network.read(cx), id);
    let check = Rc::new(move |name: &str| check_name(name, &others));
    NameForm::rename_named("Rename tool", network, named, check, window, cx);
}

impl Render for ToolsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let is_read = network.is_read();
        let tools = network.tools();
        let is_known = |wanted: &mut GitToolId| network.tool(ToolId::Git(*wanted)).is_some();
        if let Some(wanted) = self.wanted.take_if(is_known) {
            self.shown = Shown::Tool(ToolId::Git(wanted));
        }

        let deleted = self.wanted.filter(|_| is_read);
        let deleted = deleted.map(|_| banner("deleted", "The tool you opened was removed", cx));
        let shows_activity = self.shown == Shown::Activity;
        let mut known = tools.iter();
        let chosen = known.find(|(_, tool)| self.shown == Shown::Tool(tool.id()));
        let shown = chosen.or(tools.first()).filter(|_| !shows_activity);
        let shown_id = shown.map(|(_, tool)| tool.id());
        let list = self.list(&tools, shown_id, can_change, window, cx);
        let details = match shown {
            _ if shows_activity => Some(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.activity.clone())
                    .into_any_element(),
            ),
            Some(tool) => Some(self.details(tool, can_change, cx).into_any_element()),
            None => is_read.then(|| {
                div()
                    .p(px(20.))
                    .text_color(colours.muted)
                    .child("There are no tools yet")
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

fn state_of(state: &ToolState, cx: &App) -> (&'static [u8], Hsla, SharedString) {
    let colours = *palette(cx);
    let (picture, colour, text) = match state {
        ToolState::Checking => (icons::REFRESH, colours.muted, "Checking"),
        ToolState::SignedIn => (icons::CHECK, colours.good, "Signed in"),
        ToolState::NoToken => (icons::WARNING, colours.bad, "Not signed in"),
        ToolState::LoginExpired => (icons::WARNING, colours.bad, "Login expired"),
        ToolState::Unreachable(_) => (icons::WARNING, colours.bad, "Can't be reached"),
    };
    (picture, colour, text.into())
}

fn warning(name: &str, state: &ToolState) -> Option<String> {
    match state {
        ToolState::NoToken => Some(format!("Chats can't use {name} until you sign in.")),
        ToolState::LoginExpired => Some(format!("Chats can't use {name} until you sign in again.")),
        ToolState::Unreachable(reason) => Some(format!("Chats can't use {name}: {reason}")),
        ToolState::Checking | ToolState::SignedIn => None,
    }
}

/// "31 March 2027 UTC", or "Expired 14:32 UTC".
fn expiry(at: Timestamp, now: &ZonedDateTime) -> String {
    if has_passed(at.0, now) {
        return format!("Expired {}", absolute(at.0, now));
    }

    day(at.0, now) + " UTC"
}

/// "Renewed 14:02 UTC", or when it ends if Runtime cannot renew it.
fn age_of_token(status: &ToolStatus, now: &ZonedDateTime) -> Option<String> {
    if let Some(at) = status.expires_at {
        return Some(match has_passed(at.0, now) {
            true => format!("Expired {}", absolute(at.0, now)),
            false => format!("Expires {}", date_and_time(at.0, now)),
        });
    }

    let renewed = status.renewed_at?;
    Some(format!("Renewed {}", absolute(renewed.0, now)))
}
