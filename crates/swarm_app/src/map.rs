//! The map: who started whom, and who talks with whom.

use std::rc::Rc;

use gpui_kit::{component::StyledExt, prelude::FluentBuilder, *};
use runtime_protocol::id::GroupId;
use swarm_protocol::id::AgentId;
use ui_appearance::{palette, text};

use crate::{
    icons::{self, icon},
    layout::{
        BUBBLE_HEIGHT, BUBBLE_WIDTH, Curve, Layout, NODE_WIDTH, Spot, arrange, curve, started_line,
    },
    moment::{Said, Seen, said_now},
    parts::agent_picture,
    shown::{Page, Shown},
    swarm::Swarm,
    words::Mark,
};

const STARTED: Pixels = px(2.);
const TALKS: Pixels = px(2.5);

pub struct Node {
    pub agent: AgentId,
    pub name: String,
    pub group: Option<GroupId>,
    pub started_by: Option<AgentId>,
    pub detail: String,
    pub needs_you: bool,
}

impl From<Seen> for Node {
    fn from(seen: Seen) -> Self {
        Self {
            agent: seen.agent,
            name: seen.name,
            group: seen.group,
            started_by: seen.started_by,
            detail: seen.doing.words().to_owned(),
            needs_you: false,
        }
    }
}

type Pick = Rc<dyn Fn(AgentId, &mut App)>;

/// The agents as they are now.
pub fn live_map(
    swarm: &Entity<Swarm>,
    shown: &Entity<Shown>,
    room: Pixels,
    cx: &App,
) -> impl IntoElement + use<> {
    let state = swarm.read(cx);
    let (filter, picked) = (shown.read(cx).filter, shown.read(cx).picked);
    let mut nodes: Vec<Node> = state
        .agents(filter, cx)
        .into_iter()
        .map(|(agent, kept, how)| Node {
            agent,
            name: kept.value.name.clone(),
            group: kept.group(),
            started_by: kept.value.started_by,
            detail: how.text,
            needs_you: how.mark == Mark::NeedsYou,
        })
        .collect();
    nodes.sort_by_key(|node| node.agent);
    let said = said_now(state.book(), state.now(), filter);
    let picker = shown.clone();
    let pick: Pick = Rc::new(move |agent, cx| {
        picker.update(cx, |shown, cx| {
            let is_picked = shown.picked == Some(agent);
            shown.pick((!is_picked).then_some(agent), cx);
        });
    });
    map(nodes, said, picked, pick, (state, shown), room, cx)
}

/// Draws the agents, the lines from each to those it started, and what was said.
pub fn map(
    nodes: Vec<Node>,
    said: Vec<Said>,
    picked: Option<AgentId>,
    pick: Pick,
    (swarm, shown): (&Swarm, &Entity<Shown>),
    room: Pixels,
    cx: &App,
) -> impl IntoElement + use<> {
    let agents: Vec<_> = nodes
        .iter()
        .map(|node| (node.agent, node.started_by))
        .collect();
    let layout = arrange(&agents, room.as_f32());
    let colours = *palette(cx);
    let started: Vec<_> = agents
        .iter()
        .filter_map(|(agent, by)| Some((*layout.spots.get(&(*by)?)?, *layout.spots.get(agent)?)))
        .map(|(from, to)| started_line(from, to))
        .collect();
    let mut curves: Vec<Curve> = Vec::new();
    let mut talks = Vec::new();
    let mut bubbles = Vec::new();
    for said in said {
        let ends = layout.spots.get(&said.from).zip(layout.spots.get(&said.to));
        let Some((from, to)) = ends else {
            continue;
        };

        let bent = curve(&layout, *from, *to, &curves);
        curves.push(bent);
        talks.push((from.centre(), bent.bend, to.centre()));
        bubbles.push(bubble(said, bent, swarm, shown, cx));
    }

    let lines = canvas(
        |_, _, _| {},
        move |area, (), window, _| {
            for (from, to) in started {
                let mut path = PathBuilder::stroke(STARTED);
                path.move_to(area.origin + at(from));
                path.line_to(area.origin + at(to));
                if let Ok(path) = path.build() {
                    window.paint_path(path, colours.control);
                }
            }

            for (from, bend, to) in talks {
                let mut path = PathBuilder::stroke(TALKS);
                path.move_to(area.origin + at(from));
                path.curve_to(area.origin + at(to), area.origin + at(bend));
                if let Ok(path) = path.build() {
                    window.paint_path(path, colours.accent);
                }
            }
        },
    )
    .absolute()
    .size_full();
    let Layout {
        spots,
        width,
        height,
    } = layout;
    let nodes: Vec<_> = nodes
        .into_iter()
        .filter_map(|node| {
            let spot = *spots.get(&node.agent)?;
            let is_picked = picked == Some(node.agent);
            Some(node_view(node, spot, is_picked, pick.clone(), swarm, cx))
        })
        .collect();
    div().id("map-area").size_full().overflow_scroll().child(
        div()
            .relative()
            .w(px(width))
            .h(px(height))
            .child(lines)
            .children(nodes)
            .children(bubbles),
    )
}

fn at((x, y): (f32, f32)) -> Point<Pixels> {
    point(px(x), px(y))
}

fn node_view(
    node: Node,
    spot: Spot,
    is_picked: bool,
    pick: Pick,
    swarm: &Swarm,
    cx: &App,
) -> impl IntoElement + use<> {
    let colours = *palette(cx);
    let agent = node.agent;
    let colour = swarm.colour(node.group, cx);
    let badge = node.needs_you.then(|| {
        div()
            .absolute()
            .top(px(-6.))
            .right(px(-6.))
            .p(px(2.))
            .rounded_full()
            .bg(colours.background)
            .child(
                icon(icons::NEEDS_YOU)
                    .size(px(16.))
                    .text_color(colours.warning),
            )
    });
    div()
        .id(ElementId::Name(format!("node-{agent}").into()))
        .test_support()
        .role(Role::Button)
        .aria_label(format!("{}, {}", node.name, node.detail))
        .aria_selected(is_picked)
        .focusable()
        .tab_index(0)
        .absolute()
        .left(px(spot.x - NODE_WIDTH / 2.))
        .top(px(spot.y))
        .w(px(NODE_WIDTH))
        .v_flex()
        .items_center()
        .gap(px(7.))
        .px_1()
        .py_2()
        .rounded(px(12.))
        .cursor_pointer()
        .hover(|style| style.bg(colours.raised))
        .focus_visible(|style| style.bg(colours.raised))
        .when(is_picked, |this| this.bg(colours.raised))
        .child(
            div()
                .relative()
                .child(agent_picture(agent, colour, px(spot.icon_size())))
                .children(badge),
        )
        .child(
            div()
                .v_flex()
                .w_full()
                .items_center()
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .font_semibold()
                        .child(node.name),
                )
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_size(text(px(12.), cx))
                        .text_color(colours.muted)
                        .child(node.detail),
                ),
        )
        .on_click(move |_, _, cx| pick(agent, cx))
}

fn bubble(
    said: Said,
    curve: Curve,
    swarm: &Swarm,
    shown: &Entity<Shown>,
    cx: &App,
) -> impl IntoElement + use<> {
    let colours = *palette(cx);
    let from = swarm.book().name(said.from).unwrap_or_default();
    let shown = shown.clone();
    let talk = said.talk;
    div()
        .id(ElementId::Name(format!("said-{talk}").into()))
        .test_support()
        .role(Role::Link)
        .aria_label(format!("{from} says: {}", said.text))
        .focusable()
        .tab_index(0)
        .absolute()
        .left(px(curve.bubble.0))
        .top(px(curve.bubble.1))
        .w(px(BUBBLE_WIDTH))
        .max_h(px(BUBBLE_HEIGHT))
        .px(px(10.))
        .py(px(7.))
        .rounded(px(10.))
        .cursor_pointer()
        .bg(colours.selected)
        .hover(|style| style.bg(colours.hover))
        .focus_visible(|style| style.bg(colours.hover))
        .text_size(px(12.5))
        .line_height(px(17.))
        .child(div().line_clamp(3).text_ellipsis().child(said.text))
        .on_click(move |_, _, cx| {
            shown.update(cx, |shown, cx| shown.go(Page::Talk(talk), cx));
        })
}
