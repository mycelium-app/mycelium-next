//! The groups, and what the chats of each may use.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::{
    component::{
        Disableable, Selectable, StyledExt, WindowExt,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::InputState,
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    git::GitTools,
    id::{GroupId, McpServerId, PolicyId, RouteId},
    settings::{Group, GroupPolicy, Policy, Route, SettingId},
};
use ui_appearance::{
    GROUP_COLOURS, GROUP_ICONS, dialog_footer, field, group_colour, group_icon, group_tile,
    icon_button, main_button, no_group_tile, palette, pick, select, text_field, unavailable,
};

use crate::{
    icons::{self, icon},
    network::{Network, bao_tools_id, changing, git_tools_id, set, without_group},
    origin::Origin,
    tool_access::{self, set_rules},
    tool_rules::tools_of_group,
    widgets::{
        DialogTitle, after_menu, confirm_delete, header, list_entry, list_of, more, row, section,
        whole,
    },
};

/// The tick on a group's colour, which is light in both themes.
const ON_DOT: u32 = 0x17181c;

/// The group's own picture, or the one of No Group.
pub fn picture(id: Option<GroupId>, group: &Group, size: Pixels, cx: &App) -> AnyElement {
    match id {
        Some(_) => group_tile(&group.icon, &group.colour, size, cx).into_any_element(),
        None => no_group_tile(size, cx).into_any_element(),
    }
}

pub struct GroupsPage {
    network: Entity<Network>,
    chosen: Option<Option<GroupId>>,
}

/// The person wants to see the page of this MCP server.
pub struct OpenServer(pub McpServerId);

impl EventEmitter<OpenServer> for GroupsPage {}

impl GroupsPage {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |_, _, cx| cx.notify()).detach();
        Self {
            network,
            chosen: None,
        }
    }

    fn change(
        &mut self,
        id: Option<GroupId>,
        change: impl Fn(&mut Group) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.network.update(cx, |network, cx| {
            network.change(SettingId::Group(id), change, cx);
        });
    }

    fn list(
        &self,
        groups: &[(Option<GroupId>, Group)],
        shown: Option<GroupId>,
        can_change: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let entries = groups.iter().map(|(id, group)| {
            let id = *id;
            list_entry(
                format!("group-{}", name_of(id)),
                group.name.clone(),
                id == shown,
                cx,
            )
            .gap_2()
            .child(picture(id, group, px(20.), cx))
            .child(whole("name", group.name.clone()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.chosen = Some(id);
                cx.notify();
            }))
        });
        let entries: Vec<_> = entries.collect();
        let add = can_change.then(|| {
            icon_button("add", icons::ADD, "New group", cx).on_click(cx.listener(
                |this, _, window, cx| {
                    let page = Some(cx.entity());
                    GroupForm::open(page, this.network.clone(), None, window, cx);
                },
            ))
        });
        list_of("Groups", add, entries, window, cx)
    }

    fn details(
        &self,
        id: Option<GroupId>,
        group: &Group,
        groups: &[(Option<GroupId>, Group)],
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let policies = network.policies();
        let routes = network.routes();
        let machines = network.machines().unwrap_or_default().to_vec();
        let check = |key: String, label: String, checked: bool| {
            Checkbox::new(ElementId::Name(key.into()))
                .label(label)
                .checked(checked)
                .disabled(!can_change)
        };

        let mut runs_on = Vec::new();
        for machine in &machines {
            let allowed = group.machines.contains(&machine.machine);
            let machine_id = machine.machine.clone();
            let key = format!("machine-{machine_id}");
            runs_on.push(
                check(key, machine.name.clone(), allowed).on_change(cx.listener(
                    move |this, allow: &bool, _, cx| {
                        let (allow, machine) = (*allow, machine_id.clone());
                        this.change(
                            id,
                            move |group| {
                                if allow {
                                    group.machines.insert(machine.clone());
                                } else {
                                    group.machines.remove(&machine);
                                }
                            },
                            cx,
                        );
                    },
                )),
            );
        }

        let can_move = (group.machines.len() > 1).then(|| {
            check(
                "move-when-offline".to_owned(),
                "Move chats when a machine goes offline".to_owned(),
                group.move_when_offline,
            )
            .on_change(cx.listener(move |this, allow: &bool, _, cx| {
                let allow = *allow;
                this.change(id, move |group| group.move_when_offline = allow, cx);
            }))
        });

        let route_rows: Vec<AnyElement> = routes
            .iter()
            .map(|(route, details)| {
                self.route_row(id, group, *route, details, can_change, cx)
                    .into_any_element()
            })
            .collect();
        let has_routes = !route_rows.is_empty();

        let mut readers = Vec::new();
        for (reader, other) in groups {
            let reader = *reader;
            let allowed = group.readers.contains(&reader);
            let key = format!("reader-{}", name_of(reader));
            readers.push(
                div()
                    .h_flex()
                    .gap(px(7.))
                    .child(
                        check(key, String::new(), allowed)
                            .accessibility_label(other.name.clone())
                            .on_change(cx.listener(move |this, allow: &bool, _, cx| {
                                let allow = *allow;
                                this.change(
                                    id,
                                    move |group| {
                                        if allow {
                                            group.readers.insert(reader);
                                        } else {
                                            group.readers.remove(&reader);
                                        }
                                    },
                                    cx,
                                );
                            })),
                    )
                    .child(picture(reader, other, px(20.), cx))
                    .child(other.name.clone()),
            );
        }

        let page = cx.entity();
        let open_server = move |server: McpServerId, cx: &mut App| {
            page.update(cx, |_, cx| cx.emit(OpenServer(server)));
        };
        let has_internal = !self.network.read(cx).internal_servers().is_empty();
        let tools = tools_of_group(&self.network, id, group, can_change, open_server, cx);
        let git_tools = tool_access::tools_of_group(&self.network, id, group, can_change, cx);
        let menu = id.filter(|_| can_change).map(|id| self.menu(id, group, cx));
        let line = || div().mt_4().border_b_1().border_color(colours.line);
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .pr(px(20.))
                    .child(div().pl(px(20.)).child(picture(id, group, px(24.), cx)))
                    .child(
                        header(group.name.clone(), cx)
                            .flex_1()
                            .min_w_0()
                            .pl_2()
                            .pr_0(),
                    )
                    .children(menu),
            )
            .child(
                div()
                    .id("group")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb(px(20.))
                    .child(div().pt_0().child(section("Can run on", cx)))
                    .child(checks().children(runs_on))
                    .children(can_move.map(|check| div().px(px(20.)).pt_3().child(check)))
                    .child(line())
                    .child(section("Policy", cx))
                    .child(self.policy_choices(id, group, &policies, can_change, cx))
                    .child(line())
                    .child(section("Routes", cx))
                    .when(!has_routes, |this| {
                        this.child(
                            div()
                                .px(px(20.))
                                .text_color(colours.muted)
                                .child("There are no routes yet"),
                        )
                    })
                    .children(route_rows)
                    .child(line().when(has_routes, |line| line.mt_0()))
                    .child(section("MCP tools", cx).when(has_internal, |title| title.pb_0()))
                    .child(tools)
                    .child(section("Tools", cx))
                    .child(git_tools)
                    .child(section("Who can read its chats", cx))
                    .child(checks().children(readers)),
            )
    }

    fn route_row(
        &self,
        id: Option<GroupId>,
        group: &Group,
        route: RouteId,
        details: &Route,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let allowed = group.routes.contains(&route);
        let is_default = group.default_route == Some(route);
        let name = details.name.clone();
        row(cx)
            .child(
                Checkbox::new(ElementId::Name(format!("route-{route}").into()))
                    .label(name.clone())
                    .checked(allowed)
                    .disabled(!can_change)
                    .on_change(cx.listener(move |this, allow: &bool, _, cx| {
                        let allow = *allow;
                        this.change(id, move |group| allow_route(group, route, allow), cx);
                    })),
            )
            .child(div().flex_1())
            .when(is_default, |this| {
                this.child(div().text_color(colours.muted).child("Default"))
            })
            .when(allowed && !is_default && can_change, |this| {
                this.child(
                    Button::new(ElementId::Name(format!("default-{route}").into()))
                        .ghost()
                        .label("Make default")
                        .accessibility_label(format!("Make {name} the default"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.change(id, move |group| group.default_route = Some(route), cx);
                        })),
                )
            })
    }

    fn policy_choices(
        &self,
        id: Option<GroupId>,
        group: &Group,
        policies: &[(PolicyId, Policy)],
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let options = policy_options(policies);
        let choice = |key: &'static str, label: &'static str, part: PolicyPart| {
            let mut chosen = group.clone();
            let chosen = *part(&mut chosen);
            let mut known = options.iter();
            let name = known.find(|(_, policy)| *policy == chosen);
            let name = name.map_or_else(|| "Deleted policy".into(), |(name, _)| name.clone());
            let button = unavailable(select(key, label, None, name, cx), !can_change);
            let page = cx.entity();
            let choose = move |policy: GroupPolicy, _: &mut Window, cx: &mut App| {
                page.update(cx, |page, cx| {
                    page.change(id, move |group| *part(group) = policy, cx);
                });
            };
            let options = options
                .iter()
                .map(|(name, policy)| (name.clone(), *policy, *policy == chosen))
                .collect();
            let choice = pick(button, options, choose);
            field(label, choice, cx).w(ui_appearance::text(px(220.), cx))
        };
        div()
            .flex()
            .flex_wrap()
            .gap(px(28.))
            .px(px(20.))
            .child(choice("folder-policy", "Chats with a folder", |group| {
                &mut group.folder_policy
            }))
            .child(choice(
                "throwaway-policy",
                "Chats without a folder",
                |group| &mut group.throwaway_policy,
            ))
    }

    fn menu(&self, id: GroupId, group: &Group, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let network = self.network.clone();
        let name = group.name.clone();
        more("more-group", name.clone(), cx).dropdown_menu(move |menu, _, _| {
            let edit = network.clone();
            let delete = (network.clone(), name.clone());
            menu.item(
                PopupMenuItem::new("Change name and icon").on_click(after_menu(
                    move |window, cx| {
                        let network = edit.clone();
                        GroupForm::open(None, network, Some(id), window, cx);
                    },
                )),
            )
            .item(
                PopupMenuItem::new("Delete")
                    .danger()
                    .on_click(after_menu(move |window, cx| {
                        let (network, name) = delete.clone();
                        let consequence = "This cannot be undone.".to_owned();
                        confirm_delete(&name, consequence, window, cx, move |cx| {
                            network.update(cx, |network, cx| {
                                let edit =
                                    move |network: &Network| Some(without_group(network, id));
                                network.save(edit, cx);
                            });
                        });
                    })),
            )
        })
    }
}

impl Render for GroupsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let groups = network.groups();
        let mut known = groups.iter();
        let chosen = known.find(|(id, _)| self.chosen == Some(*id));
        let shown = chosen.or(groups.first()).cloned();
        let shown_id = shown.as_ref().and_then(|(id, _)| *id);
        let list = self.list(&groups, shown_id, can_change, window, cx);
        let details = shown.map(|(id, group)| {
            self.details(id, &group, &groups, can_change, cx)
                .into_any_element()
        });
        div().flex().size_full().child(list).children(details)
    }
}

/// The first route a group may use is its default.
pub fn allow_route(group: &mut Group, route: RouteId, allow: bool) {
    if allow {
        group.routes.insert(route);
        group.default_route.get_or_insert(route);
        return;
    }

    group.routes.remove(&route);
    if group.default_route == Some(route) {
        group.default_route = group.routes.first().copied();
    }
}

type PolicyPart = fn(&mut Group) -> &mut GroupPolicy;

/// What a group may choose for its chats, with a folder or without one.
fn policy_options(own: &[(PolicyId, Policy)]) -> Vec<(SharedString, GroupPolicy)> {
    let built_in = [
        ("Isolated".into(), GroupPolicy::Isolated),
        ("None".into(), GroupPolicy::None),
    ];
    let own = own.iter();
    let own = own.map(|(id, policy)| (policy.name.clone().into(), GroupPolicy::Policy(*id)));
    built_in.into_iter().chain(own).collect()
}

fn checks() -> Div {
    div()
        .h_flex()
        .flex_wrap()
        .gap_x(px(28.))
        .gap_y_3()
        .px(px(20.))
}

fn name_of(id: Option<GroupId>) -> String {
    id.map_or_else(|| "none".to_owned(), |id| id.to_string())
}

/// Makes a group, or changes how one looks.
struct GroupForm {
    network: Entity<Network>,
    origin: Entity<Origin>,
    page: Option<Entity<GroupsPage>>,
    /// The group that is changed.
    group: Option<(GroupId, Group)>,
    name: Entity<InputState>,
    error: Option<SharedString>,
    icon: &'static str,
    colour: &'static str,
    copied: Option<Option<GroupId>>,
    is_done: bool,
}

impl GroupForm {
    fn open(
        page: Option<Entity<GroupsPage>>,
        network: Entity<Network>,
        changed: Option<GroupId>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let group = changed.and_then(|id| {
            let setting = SettingId::Group(Some(id));
            let group = network.read(cx).setting::<Group>(&setting)?;
            Some((id, group))
        });
        if changed.is_some() && group.is_none() {
            return;
        }

        let again = (page.clone(), network.clone());
        let load = move |window: &mut Window, cx: &mut App| {
            let (page, network) = again.clone();
            Self::open(page, network, changed, window, cx);
        };
        let origin = Origin::new(&network, load, cx);
        let name = group.as_ref().map(|(_, group)| group.name.clone());
        let icon = group.as_ref().and_then(|(_, group)| {
            let mut icons = GROUP_ICONS.iter();
            icons.find(|(name, _)| *name == group.icon)
        });
        let colour = group.as_ref().and_then(|(_, group)| {
            let mut colours = GROUP_COLOURS.iter();
            colours.find(|(name, _)| *name == group.colour)
        });
        let view = cx.new(|cx| Self {
            network,
            origin,
            page,
            name: cx.new(|cx| InputState::new(window, cx).default_value(name.unwrap_or_default())),
            error: None,
            icon: icon.map_or(GROUP_ICONS[0].0, |(name, _)| name),
            colour: colour.map_or(GROUP_COLOURS[0].0, |(name, _)| name),
            copied: None,
            is_done: false,
            group,
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        view.update(cx, |this, _| this.is_done = false);
        let submit = view.clone();
        let title = match &view.read(cx).group {
            Some((_, group)) => format!("Change {}", group.name),
            None => "New group".to_owned(),
        };
        DialogTitle::from(title).form().open(
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            window,
            cx,
        );
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.error = Some("Enter a name".into());
            cx.notify();
            return;
        }

        if self.is_done {
            return;
        }

        self.is_done = true;
        let (icon, colour) = (self.icon, self.colour);
        if let Some((id, _)) = self.group {
            let change = move |group: &mut Group| {
                group.name.clone_from(&name);
                group.icon = icon.to_owned();
                group.colour = colour.to_owned();
            };
            let edit = changing(SettingId::Group(Some(id)), change);
            let view = cx.entity();
            let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
            Origin::save(&self.origin, edit, show, window, cx);
            return;
        }

        window.close_dialog(cx);
        let base = {
            let groups = self.network.read(cx).groups();
            let mut groups = groups.into_iter();
            let copied = self
                .copied
                .and_then(|copied| groups.find(|(id, _)| *id == copied));
            copied.map_or_else(nothing_allowed, |(_, group)| group)
        };
        let id = GroupId::generate();
        let group = Group {
            name,
            icon: icon.to_owned(),
            colour: colour.to_owned(),
            readers: [Some(id)].into(),
            ..base
        };
        let copied = self.copied;
        self.network.update(cx, |network, cx| {
            let group = set(SettingId::Group(Some(id)), &group);
            let add = move |network: &Network| {
                let mut changes = vec![group.clone()];
                let tools = network.setting::<GitTools>(&git_tools_id());
                if let (Some(copied), Some(mut tools)) = (copied, tools) {
                    let before = tools.clone();
                    for tool in tools.0.values_mut() {
                        let rules = tool.rules_of(copied);
                        set_rules(&mut tool.rules, &mut tool.no_group_rules, Some(id), rules);
                    }

                    if tools != before {
                        changes.push(set(git_tools_id(), &tools));
                    }
                }

                if let Some(copied) = copied {
                    let mut tools = network.bao_tools();
                    let before = tools.clone();
                    for tool in tools.0.values_mut() {
                        let rules = tool.rules_of(copied);
                        set_rules(&mut tool.rules, &mut tool.no_group_rules, Some(id), rules);
                    }

                    if tools != before {
                        changes.push(set(bao_tools_id(), &tools));
                    }
                }

                Some(changes)
            };
            network.save(add, cx);
        });
        if let Some(page) = &self.page {
            page.update(cx, |page, _| page.chosen = Some(Some(id)));
        }
    }

    fn looks(&self, cx: &mut Context<Self>) -> [Div; 2] {
        let colours = *palette(cx);
        let box_of = |id: &'static str, label: &'static str, chosen: bool| {
            Button::new(id)
                .ghost()
                .size(px(36.))
                .selected(chosen)
                .accessibility_label(label)
                .tooltip(label)
                .when(chosen, |this| this.bg(colours.selected))
        };
        let pictures = GROUP_ICONS.map(|(id, label)| {
            let chosen = self.icon == id;
            let picture = if chosen {
                group_tile(id, self.colour, px(26.), cx).into_any_element()
            } else {
                group_icon(id).size_4().into_any_element()
            };
            box_of(id, label, chosen)
                .when(!chosen, |this| this.bg(colours.dialog_button))
                .child(picture)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.icon = id;
                    cx.notify();
                }))
        });
        let dots = GROUP_COLOURS.map(|(id, label)| {
            let chosen = self.colour == id;
            let mark = icon(icons::CHECK).size_4().text_color(rgb(ON_DOT));
            box_of(id, label, chosen)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(22.))
                        .rounded_full()
                        .bg(group_colour(id))
                        .when(chosen, |this| this.child(mark)),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.colour = id;
                    cx.notify();
                }))
        });
        let line = || div().h_flex().flex_wrap().gap(px(6.));
        [
            field("Icon", line().children(pictures), cx),
            field("Colour", line().children(dots), cx),
        ]
    }

    fn copy_from(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let groups = self.network.read(cx).groups();
        let chosen = groups.iter().find(|(id, _)| self.copied == Some(*id));
        let name = chosen.map_or("Nothing allowed".to_owned(), |(_, group)| {
            group.name.clone()
        });
        let mut choices = vec![("Nothing allowed".to_owned(), None)];
        choices.extend(groups.into_iter().map(|(id, group)| (group.name, Some(id))));
        let form = cx.entity();
        let copied = self.copied;
        let choices = choices
            .into_iter()
            .map(|(name, id)| (name.into(), id, id == copied))
            .collect();
        pick(
            select("copy-from", "Copy access from", None, name, cx),
            choices,
            move |id, _, cx| {
                form.update(cx, |form, cx| {
                    form.copied = id;
                    cx.notify();
                });
            },
        )
    }
}

impl Render for GroupForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_new = self.group.is_none();
        let action = if is_new { "Create group" } else { "Save" };
        let copy = is_new.then(|| field("Copy access from", self.copy_from(cx), cx));
        let save = main_button("save", action, cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(text_field("Name", &self.name, self.error.as_ref(), cx))
            .children(self.looks(cx))
            .children(copy)
            .children(self.origin.read(cx).problem(cx))
            .child(dialog_footer(self.origin.read(cx).button(save, cx), cx))
    }
}

fn nothing_allowed() -> Group {
    Group {
        name: String::new(),
        icon: String::new(),
        colour: String::new(),
        machines: BTreeSet::new(),
        move_when_offline: false,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::Isolated,
        routes: BTreeSet::new(),
        default_route: None,
        tools: BTreeMap::new(),
        server_rules: BTreeMap::new(),
        readers: BTreeSet::new(),
    }
}
