//! What a group may do with a Git server.

use gpui_kit::{
    component::{StyledExt, WindowExt},
    *,
};
use runtime_protocol::{
    git::{GitRules, GitTool, PushRule},
    id::{GitToolId, GroupId},
    settings::{Group, Rule},
};
use ui_appearance::{dialog_footer, main_button, palette, pick, select, small_icon_button};

use crate::{
    icons,
    network::{Network, changing_git_tool},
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

/// The same rule for everything.
pub fn everything(rule: Rule) -> GitRules {
    let push = match rule {
        Rule::Allow => PushRule::Allow,
        Rule::Ask => PushRule::Ask,
        Rule::Deny => PushRule::Deny,
    };
    GitRules {
        fetch: rule,
        push,
        delete: rule,
    }
}

/// The rule for everything, if there is one.
fn shared(rules: GitRules) -> Option<Rule> {
    (rules == everything(rules.fetch)).then_some(rules.fetch)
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
pub fn set_rules(tool: &mut GitTool, group: Option<GroupId>, rules: GitRules) {
    match group {
        None => tool.no_group_rules = rules,
        Some(group) if rules == GitRules::DENY => drop(tool.rules.remove(&group)),
        Some(group) => drop(tool.rules.insert(group, rules)),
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
    let tools = network.read(cx).git_tools();
    let is_empty = tools.is_empty();
    let rows = tools.iter().map(|(tool, name, details)| {
        let title = div().child(name.clone());
        let tool = (*tool, name.as_str(), details);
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
    (tool, name, tool_details): (GitToolId, &str, &GitTool),
    whose: &str,
    can_change: bool,
    cx: &App,
) -> Div {
    let rules = tool_details.rules_of(group);
    let of_group = group.map_or_else(|| "none".to_owned(), |id| id.to_string());
    let key = |part: &str| ElementId::Name(format!("{part}-{tool}-{of_group}").into());
    let for_all = network.clone();
    let choose = move |rule: Rule, _: &mut Window, cx: &mut App| {
        let edit = changing_git_tool(tool, move |tool| set_rules(tool, group, everything(rule)));
        for_all.update(cx, |network, cx| {
            network.save(move |network| edit(network), cx);
        });
    };
    let select = shared_select(
        key("everything"),
        format!("{name}{whose}"),
        (shared(rules), FOR_EACH_ACTION),
        can_change,
        cx,
        choose,
    );
    let each = can_change.then(|| {
        let network = network.clone();
        let group_name = &details.name;
        let label = format!("Choose what {group_name} may do with {name}");
        small_icon_button(key("choose-actions"), icons::RIGHT, label, cx).on_click(
            move |_, window, cx| RulesForm::open(network.clone(), group, tool, window, cx),
        )
    });
    rule_row(title, select, each, cx)
}

/// Chooses a rule for each action on one tool, for one group.
struct RulesForm {
    origin: Entity<Origin>,
    title: String,
    group: Option<GroupId>,
    tool: GitToolId,
    seen: GitRules,
    rules: GitRules,
}

impl RulesForm {
    fn open(
        network: Entity<Network>,
        group: Option<GroupId>,
        tool: GitToolId,
        window: &mut Window,
        cx: &mut App,
    ) {
        let known = network.read(cx);
        let mut tools = known.git_tools().into_iter();
        let mut groups = known.groups().into_iter();
        let details = tools.find(|(id, ..)| *id == tool);
        let named = groups.find(|(id, _)| *id == group);
        let (Some((_, name, details)), Some((_, named))) = (details, named) else {
            return;
        };

        let again = network.clone();
        let load = move |window: &mut Window, cx: &mut App| {
            Self::open(again.clone(), group, tool, window, cx);
        };
        let origin = Origin::new(&network, load, cx);
        let rules = details.rules_of(group);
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

        let (group, rules) = (self.group, self.rules);
        let edit = changing_git_tool(self.tool, move |tool| set_rules(tool, group, rules));
        let view = cx.entity();
        let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
        Origin::save(&self.origin, edit, show, window, cx);
    }

    /// Changes the rules when something is chosen.
    fn choosing<T: 'static>(
        cx: &Context<Self>,
        change: impl Fn(&mut GitRules, T) + 'static,
    ) -> impl Fn(T, &mut Window, &mut App) + 'static {
        let form = cx.entity();
        move |chosen, _, cx| {
            form.update(cx, |form, cx| {
                change(&mut form.rules, chosen);
                cx.notify();
            });
        }
    }
}

impl Render for RulesForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let rules = self.rules;
        let all = shared_select(
            "everything".into(),
            "Everything".to_owned(),
            (shared(rules), FOR_EACH_ACTION),
            true,
            cx,
            Self::choosing(cx, |rules, rule| *rules = everything(rule)),
        );
        let one = |label: &'static str, rule: Rule, set: fn(&mut GitRules, Rule)| {
            let choose = Self::choosing(cx, set);
            rule_select(label.to_owned(), label.to_owned(), rule, true, cx, choose)
        };
        let (clone, delete) = ("Clone and fetch", "Delete a branch or tag");
        let fetch_rule = one(clone, rules.fetch, |rules, rule| rules.fetch = rule);
        let delete_rule = one(delete, rules.delete, |rules, rule| rules.delete = rule);
        let push = select("push", "Push", None, push_name(rules.push), cx);
        let options = PUSH_RULES.map(|rule| (push_name(rule).into(), rule, rule == rules.push));
        let choose = Self::choosing(cx, |rules, rule| rules.push = rule);
        let push_rule = pick(push, options.to_vec(), choose).into_any_element();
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
                    .child(line(div().child(clone), fetch_rule))
                    .child(line(div().child("Push"), push_rule))
                    .child(line(div().child(delete), delete_rule))
                    .child(div().border_b_1().border_color(colours.line)),
            )
            .children(origin.problem(cx))
            .child(dialog_footer(origin.button(save, cx), cx))
    }
}
