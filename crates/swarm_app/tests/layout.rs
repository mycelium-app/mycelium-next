#![allow(clippy::unwrap_used)]

use swarm_app::layout::{
    BUBBLE_HEIGHT, BUBBLE_WIDTH, Layout, NODE_HEIGHT, NODE_WIDTH, arrange, curve, started_line,
};
use swarm_protocol::id::AgentId;

fn agents<const COUNT: usize>() -> [AgentId; COUNT] {
    std::array::from_fn(|_| AgentId::generate())
}

fn overlap(one: (f32, f32), other: (f32, f32), size: (f32, f32)) -> bool {
    (one.0 - other.0).abs() < size.0 && (one.1 - other.1).abs() < size.1
}

fn assert_fits(layout: &Layout) {
    let spots: Vec<_> = layout.spots.values().collect();
    for (at, spot) in spots.iter().enumerate() {
        assert!(spot.x - NODE_WIDTH / 2. >= 0.);
        assert!(spot.x + NODE_WIDTH / 2. <= layout.width);
        assert!(spot.y + NODE_HEIGHT <= layout.height);
        for other in &spots[at + 1..] {
            let size = (NODE_WIDTH, NODE_HEIGHT);
            assert!(!overlap((spot.x, spot.y), (other.x, other.y), size));
        }
    }
}

#[test]
fn an_agent_stands_above_the_middle_of_those_it_started() {
    let [captain, first, second, alone] = agents();
    let agents = [
        (captain, None),
        (first, Some(captain)),
        (second, Some(captain)),
        (alone, None),
    ];
    let layout = arrange(&agents, 1000.);

    assert_fits(&layout);
    let spot = |agent| layout.spots[&agent];
    assert!((spot(captain).x - (spot(first).x + spot(second).x) / 2.).abs() < 0.1);
    assert!(spot(captain).y < spot(first).y);
    assert!(spot(alone).y > spot(second).y);
    assert!(spot(captain).is_root && !spot(alone).is_root);
}

#[test]
fn the_lines_to_started_agents_leave_the_name_of_the_starter_clear() {
    for count in 1..=6 {
        let [captain, started @ ..]: [AgentId; 7] = agents();
        let started = &started[..count];
        let mut agents = vec![(captain, None)];
        agents.extend(started.iter().map(|agent| (*agent, Some(captain))));
        let layout = arrange(&agents, 1000.);
        let from = layout.spots[&captain];
        let last_line_of_text = from.y + 100.;
        for agent in started {
            let (start, end) = started_line(from, layout.spots[agent]);
            let part = (last_line_of_text - start.1) / (end.1 - start.1);
            let beside = (start.0 + (end.0 - start.0) * part - from.x).abs();
            assert!(part < 0. || beside > 65., "{count} agents: {beside}");
            assert_eq!(end, layout.spots[agent].centre());
        }
    }
}

#[test]
fn many_agents_make_the_map_larger_and_never_overlap() {
    let all: [AgentId; 40] = agents();
    let started = |at: usize| (at > 0 && at < 25).then(|| all[(at - 1) / 3]);
    let agents: Vec<_> = all
        .iter()
        .enumerate()
        .map(|(at, agent)| (*agent, started(at)))
        .collect();
    for room in [360., 1280.] {
        let layout = arrange(&agents, room);
        assert_eq!(layout.spots.len(), all.len());
        assert_fits(&layout);
    }
}

#[test]
fn an_agent_whose_starter_does_not_show_stands_by_itself() {
    let [hidden, shown] = agents();
    let layout = arrange(&[(shown, Some(hidden))], 360.);

    assert_eq!(layout.spots.len(), 1);
    assert_fits(&layout);
}

#[test]
fn bubbles_of_two_talks_do_not_cover_each_other_or_an_agent() {
    let [captain, first, second] = agents();
    let agents = [
        (captain, None),
        (first, Some(captain)),
        (second, Some(captain)),
    ];
    let layout = arrange(&agents, 1000.);
    let spot = |agent| layout.spots[&agent];
    let one = curve(&layout, spot(captain), spot(first), &[]);
    let other = curve(&layout, spot(captain), spot(second), &[one]);

    assert!(!overlap(
        one.bubble,
        other.bubble,
        (BUBBLE_WIDTH, BUBBLE_HEIGHT)
    ));
    for bubble in [one.bubble, other.bubble] {
        for spot in layout.spots.values() {
            let left = spot.x - NODE_WIDTH / 2.;
            let beside = bubble.0 + BUBBLE_WIDTH <= left || bubble.0 >= left + NODE_WIDTH;
            let apart = bubble.1 + BUBBLE_HEIGHT <= spot.y || bubble.1 >= spot.y + NODE_HEIGHT;
            assert!(beside || apart);
        }
    }
}
