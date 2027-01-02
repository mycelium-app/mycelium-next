//! What a group may do with one of the Tools.

use std::{collections::BTreeMap, fmt::Display};

use gpui_kit::{
    component::{StyledExt, WindowExt},
    *,
};
use runtime_protocol::{
    bao::BaoRules,
    git::{GitRules, PushRule},
    id::{BaoToolId, GitToolId, GroupId},
    settings::{Group, Rule},
};
use ui_appearance::{dialog_footer, main_button, palette, pick, select, small_icon_button};

use crate::{
    icons,
    network::{Edit, Network, Tool, ToolId, changing_bao_tool, changing_git_tool},
    origin::Origin,
    tool_rules::{rule_name, rule_row, rule_select, shared_select},
    widgets::{DialogTitle, is_closing, row},
};

const FOR_EACH_ACTION: &str = "Chosen for each action";
const PUSH_RULES: [PushRule; 4] = [
    PushRule::Allow,
    PushRule::AskOnceForBranch,
    PushRule::Ask,
    PushRule::Deny,
];

/// What a group may do with one kind of tool.
pub trait ToolRules: Copy + PartialEq + 'static {
    type Id: Copy + Display + 'static;

    /// The same rule for everything.
    fn everything(rule: Rule) -> Self;
    /// One of its rules.
    fn first(self) -> Rule;
    fn tool(id: Self::Id) -> ToolId;
    /// `None` if this is a tool of another kind.
    fn of(tool: &Tool, group: Option<GroupId>) -> Option<Self>;
    fn giving(id: Self::Id, group: Option<GroupId>, rules: Self) -> Edit;
    /// Each action, with the control that chooses its rule.
    fn controls(self, cx: &Context<RulesForm<Self>>) -> Vec<(&'static str, AnyElement)>;

    /// The rule for everything, if there is one.
    fn shared(self) -> Option<Rule> {
        let first = self.first();
        (self == Self::everything(first)).then_some(first)
    }
}

impl ToolRules for GitRules {
    type Id = GitToolId;

    fn everything(rule: Rule) -> Self {
        let push = match rule {
            Rule::Allow => PushRule::Allow,
            Rule::Ask => PushRule::Ask,
            Rule::Deny => PushRule::Deny,
        };
        Self {
            fetch: rule,
            push,
            delete: rule,
        }
    }

    fn first(self) -> Rule {
        self.fetch
    }

    fn tool(id: GitToolId) -> ToolId {
        ToolId::Git(id)
    }

    fn of(tool: &Tool, group: Option<GroupId>) -> Option<Self> {
        match tool {
            Tool::Git(_, tool) => Some(tool.rules_of(group)),
            Tool::Bao(..) => None,
        }
    }

    fn giving(id: GitToolId, group: Option<GroupId>, rules: Self) -> Edit {
        changing_git_tool(id, move |tool| {
            set_rules(&mut tool.rules, &mut tool.no_group_rules, group, rules);
        })
    }

    fn controls(self, cx: &Context<RulesForm<Self>>) -> Vec<(&'static str, AnyElement)> {
        let fetch = ("Clone and fetch", self.fetch);
        let fetch = RulesForm::control(fetch, |rules, rule| rules.fetch = rule, cx);
        let push = select("push", "Push", None, push_name(self.push), cx);
        let options = PUSH_RULES.map(|rule| (push_name(rule).into(), rule, rule == self.push));
        let choose = RulesForm::choosing(cx, |rules: &mut Self, rule| rules.push = rule);
        let push = pick(push, options.to_vec(), choose).into_any_element();
        let delete = ("Delete a branch or tag", self.delete);
        let delete = RulesForm::control(delete, |rules, rule| rules.delete = rule, cx);
        vec![fetch, ("Push", push), delete]
    }
}

impl ToolRules for BaoRules {
    type Id = BaoToolId;

    fn everything(rule: Rule) -> Self {
        Self::same(rule)
    }

    fn first(self) -> Rule {
        self.read
    }

    fn tool(id: BaoToolId) -> ToolId {
        ToolId::Bao(id)
    }

    fn of(tool: &Tool, group: Option<GroupId>) -> Option<Self> {
        match tool {
            Tool::Bao(_, tool) => Some(tool.rules_of(group)),
            Tool::Git(..) => None,
        }
    }

    fn giving(id: BaoToolId, group: Option<GroupId>, rules: Self) -> Edit {
        changing_bao_tool(id, move |tool| {
            set_rules(&mut tool.rules, &mut tool.no_group_rules, group, rules);
        })
    }

    fn controls(self, cx: &Context<RulesForm<Self>>) -> Vec<(&'static str, AnyElement)> {
        let read = ("Read and list", self.read);
        let write = ("Write and sign", self.write);
        let delete = ("Delete", self.delete);
        vec![
            RulesForm::control(read, |rules, rule| rules.read = rule, cx),
            RulesForm::control(write, |rules, rule| rules.write = rule, cx),
            RulesForm::control(delete, |rules, rule| rules.delete = rule, cx),
        ]
    }
}

fn push_name(rule: PushRule) -> &'static str {
    match rule {
        PushRule::Allow => rule_name(Rule::Allow),
        PushRule::AskOnceForBranch => "Ask once for each branch",
        PushRule::Ask => rule_name(Rule::Ask),
        PushRule::Deny => rule_name(Rule::Deny),
    }
}

/// `None` is No Group. A group that is denied everything is not listed.
pub fn set_rules<R: ToolRules>(
    of_groups: &mut BTreeMap<GroupId, R>,
    of_no_group: &mut R,
    group: Option<GroupId>,
    rules: R,
) {
    match group {
        None => *of_no_group = rules,
        Some(group) if rules == R::everything(Rule::Deny) => drop(of_groups.remove(&group)),
        Some(group) => drop(of_groups.insert(group, rules)),
    }
}

/// The tools on the page of a group.
pub fn tools_of_group(
    network: &Entity<Network>,
    id: Option<GroupId>,
    group: &Group,
    can_change: bool,
    cx: &App,
) -> Div {
    let colours = *palette(cx);
    let tools = network.read(cx).tools();
    let is_empty = tools.is_empty();
    let rows = tools.iter().map(|(name, tool)| {
        let title = div().child(name.clone());
        let tool = (name.as_str(), tool);
        access_row(network, title, (id, group), tool, "", can_change, cx)
    });
    let rows: Vec<Div> = rows.collect();
    let nothing = is_empty.then(|| {
        div()
            .px(px(20.))
            .pb_4()
            .text_color(colours.muted)
            .child("There are no tools yet")
    });
    div()
        .children(nothing)
        .children(rows)
        .child(div().border_b_1().border_color(colours.line))
}

/// One rule for everything a group may do with a tool, or the way to one for each action.
/// `whose` ends the name of the control.
pub fn access_row(
    network: &Entity<Network>,
    title: Div,
    (group, details): (Option<GroupId>, &Group),
    (name, tool): (&str, &Tool),
    whose: &str,
    can_change: bool,
    cx: &App,
) -> Div {
    let group = (group, details);
    match tool {
        Tool::Git(id, tool) => {
            let tool = (*id, name, tool.rules_of(group.0));
            row_of_rules(network, title, group, tool, whose, can_change, cx)
        }
        Tool::Bao(id, tool) => {
            let tool = (*id, name, tool.rules_of(group.0));
            row_of_rules(network, title, group, tool, whose, can_change, cx)
        }
    }
}

fn row_of_rules<R: ToolRules>(
    network: &Entity<Network>,
    title: Div,
    (group, details): (Option<GroupId>, &Group),
    (tool, name, rules): (R::Id, &str, R),
    whose: &str,
    can_change: bool,
    cx: &App,
) -> Div {
    let of_group = group.map_or_else(|| "none".to_owned(), |id| id.to_string());
    let key = |part: &str| ElementId::Name(format!("{part}-{tool}-{of_group}").into());
    let for_all = network.clone();
    let choose = move |rule: Rule, _: &mut Window, cx: &mut App| {
        let edit = R::giving(tool, group, R::everything(rule));
        for_all.update(cx, |network, cx| {
            network.save(move |network| edit(network), cx);
        });
    };
    let select = shared_select(
        key("everything"),
        format!("{name}{whose}"),
        (rules.shared(), FOR_EACH_ACTION),
        can_change,
        cx,
        choose,
    );
    let each = can_change.then(|| {
        let network = network.clone();
        let group_name = &details.name;
        let label = format!("Choose what {group_name} may do with {name}");
        small_icon_button(key("choose-actions"), icons::RIGHT, label, cx).on_click(
            move |_, window, cx| RulesForm::<R>::open(network.clone(), group, tool, window, cx),
        )
    });
    rule_row(title, select, each, cx)
}

/// Chooses a rule for each action on one tool, for one group.
pub struct RulesForm<R: ToolRules> {
    origin: Entity<Origin>,
    title: String,
    group: Option<GroupId>,
    tool: R::Id,
    seen: R,
    rules: R,
}

impl<R: ToolRules> RulesForm<R> {
    fn open(
        network: Entity<Network>,
        group: Option<GroupId>,
        tool: R::Id,
        window: &mut Window,
        cx: &mut App,
    ) {
        let known = network.read(cx);
        let mut groups = known.groups().into_iter();
        let details = known.tool(R::tool(tool));
        let named = groups.find(|(id, _)| *id == group);
        let (Some((name, details)), Some((_, named))) = (details, named) else {
            return;
        };
        let Some(rules) = R::of(&details, group) else {
            return;
        };

        let again = network.clone();
        let load = move |window: &mut Window, cx: &mut App| {
            Self::open(again.clone(), group, tool, window, cx);
        };
        let origin = Origin::new(&network, load, cx);
        let view = cx.new(|_| Self {
            origin,
            title: format!("{name} for {}", named.name),
            group,
            tool,
            seen: rules,
            rules,
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let title = view.read(cx).title.clone();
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

        if self.rules == self.seen {
            window.close_dialog(cx);
            return;
        }

        let edit = R::giving(self.tool, self.group, self.rules);
        let view = cx.entity();
        let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
        Origin::save(&self.origin, edit, show, window, cx);
    }

    /// Changes the rules when something is chosen.
    fn choosing<T: 'static>(
        cx: &Context<Self>,
        change: impl Fn(&mut R, T) + 'static,
    ) -> impl Fn(T, &mut Window, &mut App) + 'static {
        let form = cx.entity();
        move |chosen, _, cx| {
            form.update(cx, |form, cx| {
                change(&mut form.rules, chosen);
                cx.notify();
            });
        }
    }

    /// An action, with what chooses its rule.
    fn control(
        (action, rule): (&'static str, Rule),
        set: fn(&mut R, Rule),
        cx: &Context<Self>,
    ) -> (&'static str, AnyElement) {
        let choose = Self::choosing(cx, set);
        let control = rule_select(action.to_owned(), action.to_owned(), rule, true, cx, choose);
        (action, control)
    }
}

impl<R: ToolRules> Render for RulesForm<R> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let rules = self.rules;
        let all = shared_select(
            "everything".into(),
            "Everything".to_owned(),
            (rules.shared(), FOR_EACH_ACTION),
            true,
            cx,
            Self::choosing(cx, |rules, rule| *rules = R::everything(rule)),
        );
        let line = |title: Div, control: AnyElement| {
            row(cx)
                .flex_wrap()
                .child(title.flex_1().min_w(ui_appearance::text(px(120.), cx)))
                .child(
                    div()
                        .w(ui_appearance::text(px(230.), cx))
                        .max_w_full()
                        .flex_none()
                        .py(px(5.))
                        .child(control),
                )
        };
        let actions = rules.controls(cx).into_iter();
        let actions = actions.map(|(action, control)| line(div().child(action), control));
        let actions: Vec<Div> = actions.collect();
        let save = main_button("save", "Save", cx)
            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)));
        let origin = self.origin.read(cx);
        div()
            .v_flex()
            .gap(px(14.))
            .child(
                div()
                    .mx(px(-20.))
                    .child(line(
                        div().font_weight(FontWeight::SEMIBOLD).child("Everything"),
                        all,
                    ))
                    .children(actions)
                    .child(div().border_b_1().border_color(colours.line)),
            )
            .children(origin.problem(cx))
            .child(dialog_footer(origin.button(save, cx), cx))
    }
}
