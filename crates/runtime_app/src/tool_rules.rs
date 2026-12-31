//! What a group may do with the tools of the MCP servers.

use std::{collections::BTreeMap, rc::Rc};

use gpui_kit::{
    component::{
        StyledExt, WindowExt,
        button::{Button, ButtonVariants},
        input::InputState,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    app::Kind,
    id::{GroupId, McpServerId},
    mcp::ToolSummary,
    settings::{Group, McpServer, Rule, SettingId},
};

use ui_appearance::{
    TextBox, dialog_footer, main_button, palette, pick, select, small_icon_button, unavailable,
};

use crate::{
    groups,
    icons::{self, icon},
    mcp::{CONNECTED, is_connected, state_of, state_of_account},
    network::{Edit, Network, set},
    origin::Origin,
    widgets::{DialogTitle, is_closing, list_title, now, row, section},
};

const RULES: [Rule; 3] = [Rule::Allow, Rule::Ask, Rule::Deny];
const FOR_EACH_TOOL: &str = "Chosen for each tool";

pub fn rule_name(rule: Rule) -> &'static str {
    match rule {
        Rule::Allow => "Always allow",
        Rule::Ask => "Ask",
        Rule::Deny => "Deny",
    }
}

pub fn title_of(tool: &ToolSummary) -> String {
    tool.title.clone().unwrap_or_else(|| tool.tool.clone())
}

/// A rule that counts for the tool anyway is not listed, except a `Deny` that no rule of
/// the server gives it. That one was chosen, and an import must not replace it.
fn set_rule(group: &mut Group, server: McpServerId, tool: &str, kind: Option<Kind>, rule: Rule) {
    let mut rules = group.tools.remove(&server).unwrap_or_default();
    rules.remove(tool);
    let has_server_rule = group.server_rules.contains_key(&server);
    let is_chosen_deny = rule == Rule::Deny && !has_server_rule;
    if is_chosen_deny || rule != group.tool_rule(server, tool, kind) {
        rules.insert(tool.to_owned(), rule);
    }

    if !rules.is_empty() {
        group.tools.insert(server, rules);
    }
}

/// Replaces the rules for the tools of a server with one that also covers the
/// tools it adds later. Without one, the tools of an internal server have the
/// rules of their kinds, and all others are denied. A chosen `Deny` is saved too.
pub fn set_server_rule(group: &mut Group, server: McpServerId, rule: Rule) {
    group.tools.remove(&server);
    group.server_rules.insert(server, rule);
}

/// Changes what a group may do with the tools of a server.
fn changing_rules(
    group: Option<GroupId>,
    server: McpServerId,
    is_internal: bool,
    change: impl Fn(&mut Group) + 'static,
) -> Edit {
    Rc::new(move |network: &Network| {
        if !is_internal && network.router_account(server).is_none() {
            network.setting::<McpServer>(&SettingId::McpServer(server))?;
        }

        let id = SettingId::Group(group);
        let mut group = network.setting(&id)?;
        change(&mut group);
        Some(vec![set(id, &group)])
    })
}

/// Shows a rule, and lets the person choose another one.
pub fn rule_select(
    id: String,
    label: String,
    rule: Rule,
    can_change: bool,
    cx: &App,
    choose: impl Fn(Rule, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let button = select(ElementId::Name(id.into()), label, None, rule_name(rule), cx);
    let button = unavailable(button, !can_change);
    pick(button, options(Some(rule)), choose).into_any_element()
}

fn options(chosen: Option<Rule>) -> Vec<(SharedString, Rule, bool)> {
    let options = RULES.map(|rule| (rule_name(rule).into(), rule, chosen == Some(rule)));
    options.to_vec()
}

/// The part of a group's page about MCP tools, with a line for each server.
pub fn tools_of_group<F: Fn(McpServerId, &mut App) + Clone + 'static>(
    network: &Entity<Network>,
    id: Option<GroupId>,
    group: &Group,
    can_change: bool,
    open_server: F,
    cx: &App,
) -> impl IntoElement + use<F> {
    let colours = *palette(cx);
    let internal = network.read(cx).internal_servers();
    let known = network.read(cx);
    let (servers, routers) = known.servers_and_routers();
    let has_own_tools = |id| {
        let status = known.mcp_status(id);
        status.is_some_and(|status| !status.tools.is_empty())
    };
    let routers = routers.into_iter().filter(|(id, _)| has_own_tools(*id));
    let accounts = known.router_accounts().into_iter();
    let accounts = accounts.map(|(id, name, _)| (id, name));
    let named = |(id, server): (McpServerId, McpServer)| (id, server.name);
    let servers = servers.into_iter().map(named).chain(accounts);
    let servers: Vec<(McpServerId, String)> = servers.chain(routers.map(named)).collect();
    let has_internal = !internal.is_empty();
    let has_servers = !servers.is_empty();
    let is_empty = !has_internal && !has_servers;
    let line = || div().border_b_1().border_color(colours.line);
    let title = |title| list_title(title, cx).px(px(20.)).pb(px(6.));
    let internal_rows: Vec<Div> = internal
        .into_iter()
        .map(|(server, name)| {
            let title = div().child(name.clone());
            let server = (server, name.as_str());
            access_row(network, title, (id, group), server, "", can_change, cx)
        })
        .collect();
    let rows: Vec<AnyElement> = servers
        .into_iter()
        .map(|(server, name)| {
            let status = network.read(cx).mcp_status(server);
            let apart = status.and_then(|status| {
                if status.account.is_some() {
                    let state = state_of_account(status, &now(), cx);
                    return state.filter(|(_, _, text)| text != CONNECTED);
                }

                let (picture, colour, text) = state_of(status, cx);
                (!is_connected(&status.state)).then(|| (picture, colour, text.into()))
            });
            let apart = apart.map(|(picture, colour, text)| {
                let open_server = open_server.clone();
                Button::new(ElementId::Name(format!("state-{server}").into()))
                    .link()
                    .px_0()
                    .flex_none()
                    .icon(icon(picture).text_color(colour))
                    .label(text.clone())
                    .accessibility_label(format!("{name}: {text}"))
                    .on_click(move |_, _, cx| open_server(server, cx))
            });
            let title = div()
                .h_flex()
                .gap_4()
                .child(div().flex_1().min_w_0().child(name.clone()))
                .children(apart);
            access_row(
                network,
                title,
                (id, group),
                (server, &name),
                "",
                can_change,
                cx,
            )
            .into_any_element()
        })
        .collect();
    div()
        .when(is_empty, |this| {
            this.child(
                div()
                    .px(px(20.))
                    .text_color(colours.muted)
                    .child("There are no MCP servers yet"),
            )
        })
        .when(has_internal, |this| {
            this.child(title("Internal").pt_2())
                .children(internal_rows)
                .child(line())
        })
        .when(has_internal && has_servers, |this| {
            this.child(title("Servers").pt_4())
        })
        .children(rows)
        .when(has_servers || is_empty, |this| {
            this.child(line().when(is_empty, |line| line.mt_4()))
        })
}

/// The part of a page that says what each group may do. `row` gets the group with its
/// picture and name.
pub fn access_of_groups(
    network: &Entity<Network>,
    cx: &App,
    row: impl Fn(Option<GroupId>, &Group, Div) -> Div,
) -> Stateful<Div> {
    let colours = *palette(cx);
    let groups = network.read(cx).groups();
    let rows = groups.iter().map(|(id, group)| {
        let title = div()
            .h_flex()
            .gap(px(7.))
            .child(groups::picture(*id, group, px(20.), cx))
            .child(div().min_w_0().child(group.name.clone()));
        row(*id, group, title)
    });
    let rows: Vec<Div> = rows.collect();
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

/// What a group may do with the tools of a server: one rule for all of them, or
/// the way to a rule for each. `whose` ends the names of its controls.
pub fn access_row(
    network: &Entity<Network>,
    title: Div,
    (id, group): (Option<GroupId>, &Group),
    (server, name): (McpServerId, &str),
    whose: &str,
    can_change: bool,
    cx: &App,
) -> Div {
    let status = network.read(cx).mcp_status(server);
    let tools = status.map_or(Vec::new(), |status| status.tools.clone());
    let is_internal = status.is_some_and(|status| status.app.is_some());
    let shared = shared_rule(group, server, &tools, is_internal);
    let of_group = id.map_or_else(|| "none".to_owned(), |id| id.to_string());
    let key = |part: &str| ElementId::Name(format!("{part}-{server}-{of_group}").into());
    let has_tools = !tools.is_empty();
    let for_all = network.clone();
    let choose = move |rule: Rule, _: &mut Window, cx: &mut App| {
        let change = move |group: &mut Group| set_server_rule(group, server, rule);
        let edit = changing_rules(id, server, is_internal, change);
        for_all.update(cx, |network, cx| {
            network.save(move |network| edit(network), cx);
        });
    };
    let label = format!("{name}{whose}");
    let select = shared_select(
        key("tools"),
        label,
        (shared, FOR_EACH_TOOL),
        can_change,
        cx,
        choose,
    );
    let each = (network.clone(), group.clone(), name.to_owned());
    let choose_tools = (can_change && has_tools).then(|| {
        let label = format!("Choose {name} tools{whose}");
        small_icon_button(key("choose-tools"), icons::RIGHT, label, cx).on_click(
            move |_, window, cx| {
                let (network, group, name) = each.clone();
                let tools = tools.clone();
                ToolsForm::open(network, (id, group), (server, name), tools, window, cx);
            },
        )
    });
    rule_row(title, select, choose_tools, cx)
}

/// What a rule is about, the rule, and the way to a rule for each part of it.
pub fn rule_row(title: Div, select: AnyElement, each: Option<Button>, cx: &App) -> Div {
    row(cx)
        .flex_wrap()
        .child(title.flex_1().min_w_0())
        .child(
            div()
                .w(ui_appearance::text(px(220.), cx))
                .max_w_full()
                .flex_none()
                .py(px(5.))
                .child(select),
        )
        .child(div().w(px(24.)).flex_none().children(each))
}

/// Shows the rule that several things have, or `mixed` if they have different ones.
pub fn shared_select(
    id: ElementId,
    label: String,
    (shared, mixed): (Option<Rule>, &'static str),
    can_change: bool,
    cx: &App,
    choose: impl Fn(Rule, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let shown = shared.map_or(mixed, rule_name);
    let button = select(id, label, None, shown, cx);
    let button = unavailable(button, !can_change);
    pick(button, options(shared), choose).into_any_element()
}

/// The rule of the server, unless a tool has another one. That also counts for a
/// tool that the server no longer has, as it may come back. An internal server
/// without a rule has the one that all of its tools share.
fn shared_rule(
    group: &Group,
    server: McpServerId,
    tools: &[ToolSummary],
    is_internal: bool,
) -> Option<Rule> {
    let own = group.tools.get(&server).into_iter();
    let own = own.flat_map(BTreeMap::values).copied();
    let is_by_kind = is_internal && !group.server_rules.contains_key(&server);
    let by_kind = tools.iter().filter(|_| is_by_kind);
    let by_kind = by_kind.map(|tool| group.tool_rule(server, &tool.tool, tool.kind));
    let of_server = (!is_by_kind).then(|| group.server_rule(server));
    let mut rules = of_server.into_iter().chain(by_kind).chain(own);
    let first = rules.next()?;
    rules.all(|rule| rule == first).then_some(first)
}

/// Chooses a rule for each tool of one server, for one group.
struct ToolsForm {
    origin: Entity<Origin>,
    title: SharedString,
    group: Option<GroupId>,
    server: McpServerId,
    is_internal: bool,
    tools: Vec<ToolSummary>,
    /// Also of tools that the server no longer has.
    seen: BTreeMap<String, Rule>,
    rules: BTreeMap<String, Rule>,
    server_rule: Rule,
    /// The server's rule was chosen here, which ends the rules of its tools.
    is_chosen_for_all: bool,
    search: Entity<InputState>,
}

impl ToolsForm {
    fn open(
        network: Entity<Network>,
        (group, details): (Option<GroupId>, Group),
        (server, name): (McpServerId, String),
        tools: Vec<ToolSummary>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let again = (network.clone(), name.clone(), tools.clone());
        let load = move |window: &mut Window, cx: &mut App| {
            let (network, name, tools) = again.clone();
            let details = network.read(cx).setting::<Group>(&SettingId::Group(group));
            if let Some(details) = details {
                let group = (group, details);
                Self::open(network, group, (server, name), tools, window, cx);
            }
        };
        let origin = Origin::new(&network, load, cx);
        let rules = tools.iter().map(|tool| {
            let rule = details.tool_rule(server, &tool.tool, tool.kind);
            (tool.tool.clone(), rule)
        });
        let own = details.tools.get(&server).cloned().unwrap_or_default();
        let rules: BTreeMap<_, _> = rules.chain(own).collect();
        let server_rule = details.server_rule(server);
        let status = network.read(cx).mcp_status(server);
        let is_internal = status.is_some_and(|status| status.app.is_some());
        let title = format!("{name} tools for {}", details.name);
        let view = cx.new(|cx| {
            let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a tool"));
            cx.observe(&search, |_, _, cx| cx.notify()).detach();
            Self {
                origin,
                title: title.into(),
                group,
                server,
                is_internal,
                tools,
                seen: rules.clone(),
                rules,
                server_rule,
                is_chosen_for_all: false,
                search,
            }
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let this = view.read(cx);
        let title = this.title.to_string();
        let submit = view.clone();
        DialogTitle::from(title).form().open(
            view,
            move |window, cx| submit.update(cx, |this, cx| this.save(window, cx)),
            window,
            cx,
        );
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        let (server, is_internal) = (self.server, self.is_internal);
        let tools = self.tools.iter();
        let kinds = tools.filter_map(|tool| Some((tool.tool.clone(), tool.kind?)));
        let kinds: BTreeMap<String, Kind> = kinds.collect();
        let for_all = self.is_chosen_for_all.then_some(self.server_rule);
        let mut changed = self.rules.clone();
        changed.retain(|tool, rule| for_all.or(self.seen.get(tool).copied()) != Some(*rule));
        if for_all.is_none() && changed.is_empty() {
            window.close_dialog(cx);
            return;
        }

        let change = move |group: &mut Group| {
            if let Some(rule) = for_all {
                set_server_rule(group, server, rule);
            }

            for (tool, rule) in &changed {
                set_rule(group, server, tool, kinds.get(tool).copied(), *rule);
            }
        };
        let edit = changing_rules(self.group, server, is_internal, change);
        let view = cx.entity();
        let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
        Origin::save(&self.origin, edit, show, window, cx);
    }
}

impl Render for ToolsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let form = cx.entity();
        let choose_all = move |rule: Rule, _: &mut Window, cx: &mut App| {
            form.update(cx, |form, cx| {
                form.server_rule = rule;
                form.is_chosen_for_all = true;
                form.rules.values_mut().for_each(|known| *known = rule);
                cx.notify();
            });
        };
        let mut rules = self.rules.values();
        let is_shared = rules.all(|rule| *rule == self.server_rule);
        let shared = is_shared.then_some(self.server_rule);
        let all = shared_select(
            "all-tools".into(),
            "All tools".to_owned(),
            (shared, FOR_EACH_TOOL),
            true,
            cx,
            choose_all,
        );
        let is_internal = self.is_internal;
        let width = if is_internal { px(160.) } else { px(190.) };
        let control = |control: AnyElement| {
            div()
                .w(ui_appearance::text(width, cx))
                .flex_none()
                .py(px(5.))
                .child(control)
        };
        let search = self.search.read(cx).value().trim().to_lowercase();
        let has = |text: &str| text.to_lowercase().contains(&search);
        let found = self.tools.iter();
        let rows: Vec<AnyElement> = found
            .filter(|tool| has(&title_of(tool)) || has(&tool.tool))
            .map(|tool| {
                let title = title_of(tool);
                let name = tool.tool.clone();
                let rule = self.rules.get(&name).copied().unwrap_or(Rule::Deny);
                let form = cx.entity();
                let choose = move |rule: Rule, _: &mut Window, cx: &mut App| {
                    form.update(cx, |form, cx| {
                        form.rules.insert(name.clone(), rule);
                        cx.notify();
                    });
                };
                let id = format!("rule-{}", tool.tool);
                row(cx)
                    .child(div().flex_1().min_w_0().child(title.clone()))
                    .child(control(rule_select(id, title, rule, true, cx, choose)))
                    .into_any_element()
            })
            .collect();
        let save = main_button("save", "Save", cx)
            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(
                div()
                    .mx(px(-20.))
                    .when(!is_internal, |this| {
                        this.child(
                            row(cx)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("All tools"),
                                )
                                .child(control(all)),
                        )
                        .child(
                            div()
                                .px(px(20.))
                                .py_3()
                                .border_t_1()
                                .border_color(colours.line)
                                .child(TextBox::new("Find a tool", &self.search)),
                        )
                    })
                    .child(
                        div()
                            .id("tools-of-group")
                            .max_h(px(400.))
                            .overflow_y_scroll()
                            .when(rows.is_empty(), |this| {
                                this.child(
                                    row(cx).text_color(colours.muted).child("No tool matches"),
                                )
                            })
                            .children(rows)
                            .child(div().border_b_1().border_color(colours.line)),
                    ),
            )
            .children(self.origin.read(cx).problem(cx))
            .child(dialog_footer(self.origin.read(cx).button(save, cx), cx))
    }
}

/// What each group may do with something that is added. All are denied it at first.
pub struct RulesOfNew {
    network: Entity<Network>,
    /// Stands before the name of the group in what a screen reader says.
    said_before: &'static str,
    chosen: BTreeMap<Option<GroupId>, Rule>,
}

impl RulesOfNew {
    pub fn new(network: Entity<Network>, said_before: &'static str, cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self {
            network,
            said_before,
            chosen: BTreeMap::new(),
        })
    }

    pub fn chosen(&self) -> &BTreeMap<Option<GroupId>, Rule> {
        &self.chosen
    }
}

impl Render for RulesOfNew {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let groups = self.network.read(cx).groups();
        let rows: Vec<Div> = groups
            .iter()
            .map(|(id, group)| {
                let id = *id;
                let rule = self.chosen.get(&id).copied().unwrap_or(Rule::Deny);
                let form = cx.entity();
                let key = id.map_or_else(|| "none".to_owned(), |id| id.to_string());
                let choose = move |rule: Rule, _: &mut Window, cx: &mut App| {
                    form.update(cx, |form, cx| {
                        form.chosen.insert(id, rule);
                        cx.notify();
                    });
                };
                let label = format!("{}{}", self.said_before, group.name);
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
        div()
            .id("rules")
            .mx(px(-20.))
            .max_h(px(260.))
            .overflow_y_scroll()
            .children(rows)
            .child(div().border_b_1().border_color(colours.line))
    }
}
