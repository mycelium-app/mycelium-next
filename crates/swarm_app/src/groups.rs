//! What the agents of each group may do.

use gpui_kit::{component::StyledExt, prelude::FluentBuilder, *};
use runtime_protocol::{
    id::GroupId,
    settings::{Group, Rule},
};
use swarm_protocol::action::Action;
use ui_appearance::{group_icon, palette, pick, row, select, text};

use crate::{swarm::Swarm, words::all_of};

/// The widest that the names of the groups get, so that the choices stay near them.
const NAME: Pixels = px(260.);
const ON: Pixels = px(120.);
const TALKS_WITH: Pixels = px(190.);
const STARTS: Pixels = px(150.);
const ON_COLOUR: u32 = 0x17181c;
const RULES: [(Rule, &str); 3] = [
    (Rule::Allow, "Always allow"),
    (Rule::Ask, "Ask"),
    (Rule::Deny, "Deny"),
];

/// `is_narrow` puts the choices of a group under its name.
pub fn groups(swarm: &Entity<Swarm>, is_narrow: bool, cx: &App) -> impl IntoElement + use<> {
    let state = swarm.read(cx);
    let groups = state.groups(cx);
    let rows: Vec<_> = groups
        .iter()
        .map(|(id, group)| group_row(*id, group, &groups, swarm, is_narrow, cx))
        .collect();
    let head = [
        ("Agents", ON),
        ("Its agents may talk with", TALKS_WITH),
        ("Starting other agents", STARTS),
    ];
    let head = div()
        .h_flex()
        .h(row(px(36.), cx))
        .gap_6()
        .px_6()
        .text_size(text(px(12.5), cx))
        .text_color(palette(cx).muted)
        .child(div().flex_1().max_w(NAME).child("Group"))
        .children(head.map(|(name, width)| div().w(width).flex_none().child(name)));
    div()
        .id("groups-page")
        .size_full()
        .overflow_y_scroll()
        .pb_4()
        .when(!is_narrow, |this| this.child(head))
        .children(rows)
}

fn group_row(
    id: Option<GroupId>,
    group: &Group,
    all: &[(Option<GroupId>, Group)],
    swarm: &Entity<Swarm>,
    is_narrow: bool,
    cx: &App,
) -> impl IntoElement + use<> {
    let name = SharedString::from(group.name.clone());
    let state = swarm.read(cx);
    let picture = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded_full()
        .bg(state.colour(id, cx))
        .text_color(rgb(ON_COLOUR))
        .child(group_icon(&group.icon).size(px(14.)));
    let title = div()
        .h_flex()
        .flex_1()
        .min_w_0()
        .when(!is_narrow, |this| this.max_w(NAME))
        .gap(px(10.))
        .child(picture)
        .child(div().min_w_0().truncate().child(name.clone()));
    let choices = div()
        .h_flex()
        .flex_wrap()
        .when(!is_narrow, |this| this.flex_none())
        .gap_x_6()
        .gap_y_2()
        .child(div().w(ON).child(on_or_off(id, &name, swarm, cx)))
        .child(
            div()
                .w(TALKS_WITH)
                .child(talks_with(id, &name, all, swarm, cx)),
        )
        .child(div().w(STARTS).child(starts_others(id, &name, swarm, cx)));
    div()
        .id(ElementId::Name(format!("group-{name}").into()))
        .test_support()
        .role(Role::Group)
        .aria_label(name)
        .flex()
        .map(|this| {
            if is_narrow {
                this.flex_col().gap_2().py_3()
            } else {
                this.items_center().gap_6().min_h(row(px(46.), cx))
            }
        })
        .px_6()
        .child(title)
        .child(choices)
}

fn on_or_off(
    id: Option<GroupId>,
    name: &SharedString,
    swarm: &Entity<Swarm>,
    cx: &App,
) -> impl IntoElement + use<> {
    let is_on = swarm.read(cx).book().choices(id).on;
    let button = select(
        ElementId::Name(format!("on-{name}").into()),
        format!("{name}, agents"),
        None,
        if is_on { "On" } else { "Off" },
        cx,
    );
    let options = vec![("On".into(), true, is_on), ("Off".into(), false, !is_on)];
    let swarm = swarm.clone();
    pick(button, options, move |on, _, cx| {
        swarm.update(cx, |swarm, cx| {
            let mut choices = swarm.book().choices(id);
            choices.on = on;
            swarm.act(Action::ChangeGroup { group: id, choices }, cx);
        });
    })
}

fn talks_with(
    id: Option<GroupId>,
    name: &SharedString,
    all: &[(Option<GroupId>, Group)],
    swarm: &Entity<Swarm>,
    cx: &App,
) -> impl IntoElement + use<> {
    let book = swarm.read(cx).book();
    let may_talk: Vec<String> = all
        .iter()
        .filter(|(other, _)| book.may_talk(id, *other))
        .map(|(_, group)| group.name.clone())
        .collect();
    let value = if may_talk.len() < 2 {
        "Nobody else".to_owned()
    } else {
        all_of(&may_talk)
    };
    let options = all
        .iter()
        .filter(|(other, _)| *other != id)
        .map(|(other, group)| {
            let is_chosen = book.may_talk(id, *other);
            (group.name.clone().into(), (*other, is_chosen), is_chosen)
        })
        .collect();
    let button = select(
        ElementId::Name(format!("talks-with-{name}").into()),
        format!("{name}, talks with"),
        None,
        value,
        cx,
    );
    let swarm = swarm.clone();
    pick(button, options, move |(other, was_chosen), _, cx| {
        swarm.update(cx, |swarm, cx| {
            let mut choices = swarm.book().choices(id);
            if was_chosen {
                choices.talks_with.remove(&other);
            } else {
                choices.talks_with.insert(other);
            }

            swarm.act(Action::ChangeGroup { group: id, choices }, cx);
        });
    })
}

fn starts_others(
    id: Option<GroupId>,
    name: &SharedString,
    swarm: &Entity<Swarm>,
    cx: &App,
) -> impl IntoElement + use<> {
    let chosen = swarm.read(cx).start_rule(id, cx);
    let mut names = RULES.iter();
    let value = names
        .find(|(rule, _)| *rule == chosen)
        .map_or("Ask", |(_, name)| *name);
    let options = RULES
        .iter()
        .map(|(rule, name)| ((*name).into(), *rule, *rule == chosen))
        .collect();
    let button = select(
        ElementId::Name(format!("starts-{name}").into()),
        format!("{name}, starts agents"),
        None,
        value,
        cx,
    );
    let swarm = swarm.clone();
    pick(button, options, move |rule, _, cx| {
        swarm.update(cx, |swarm, cx| swarm.set_start_rule(id, rule, cx));
    })
}
