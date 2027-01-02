#![allow(clippy::unwrap_used)]

use gpui_kit::{Bounds, Pixels, Point, point, px};
use runtime_app::arrange::{Arrangement, Layer, Link, Node, Plan, Pointed, arrange};

/// The narrowest window that people use, the narrowest with a wide side, the usual one and
/// a wide one, each without the side.
const WIDTHS: [f32; 4] = [312., 588., 948., 1600.];
/// The widths at which a label fits between two boxes.
const ROOMY: [f32; 2] = [948., 1600.];

fn link(from: usize, to: usize) -> Link {
    Link {
        ends: [from, to],
        through: None,
        label: px(113.),
    }
}

/// Nodes of which the first third are control plane nodes.
fn plan(count: usize, links: Vec<Link>, width: f32) -> Plan {
    let nodes = (0..count).map(|number| Node {
        layer: if number <= count / 3 {
            Layer::Middle
        } else {
            Layer::Bottom
        },
        key: format!("node-{number:02}"),
    });
    Plan {
        nodes: nodes.collect(),
        links,
        width: px(width),
        box_height: px(108.),
        label_height: px(18.),
    }
}

fn fully_connected(count: usize) -> Vec<Link> {
    let pairs = (0..count).flat_map(|one| (one + 1..count).map(move |other| (one, other)));
    pairs.map(|(one, other)| link(one, other)).collect()
}

fn star(count: usize) -> Vec<Link> {
    (1..count).map(|other| link(0, other)).collect()
}

fn chain(count: usize) -> Vec<Link> {
    (1..count).map(|other| link(other - 1, other)).collect()
}

/// The last box is a relay that every other node uses to reach the first one. The one
/// before it is a phone that is offline.
fn with_relay(count: usize) -> Vec<Link> {
    let (phone, relay) = (count.saturating_sub(2), count - 1);
    let links = (1..phone).map(|other| Link {
        through: (other % 2 == 0).then_some(relay),
        label: px(if other % 2 == 0 { 60. } else { 113. }),
        ..link(0, other)
    });
    links.collect()
}

type Kind = fn(usize) -> Vec<Link>;

/// Every network that the rules hold for, with its name.
fn networks(width: f32) -> Vec<(String, Plan)> {
    let kinds: [(&str, Kind); 5] = [
        ("fully connected", fully_connected),
        ("star", star),
        ("chain", chain),
        ("relay and phone", with_relay),
        ("no connections", |_| Vec::new()),
    ];
    let networks = kinds.into_iter().flat_map(|(name, links)| {
        (2..=12).map(move |count| {
            let name = format!("{name}, {count} nodes, {width}");
            (name, plan(count, links(count), width))
        })
    });
    networks.collect()
}

type Part = [Point<Pixels>; 2];

fn parts(map: &Arrangement, link: usize) -> Vec<Part> {
    let points = &map.links[link].points;
    points.windows(2).map(|part| [part[0], part[1]]).collect()
}

/// Whether a line runs through this area, found by walking along it.
fn is_on(area: Bounds<Pixels>, [from, to]: Part) -> bool {
    (0..=400_u16).any(|step| {
        let share = f32::from(step) / 400.;
        let way = to - from;
        area.contains(&(from + point(way.x * share, way.y * share)))
    })
}

fn is_near(one: Point<Pixels>, other: Point<Pixels>) -> bool {
    let apart = one - other;
    apart.x.abs() < px(0.01) && apart.y.abs() < px(0.01)
}

fn is_same(one: Part, other: Part) -> bool {
    one == other || one == [other[1], other[0]]
}

fn cross([a, b]: Part, [c, d]: Part) -> bool {
    let is_joined = [a, b].iter().any(|end| *end == c || *end == d);
    let side = |from: Point<Pixels>, to: Point<Pixels>, at: Point<Pixels>| {
        let (way, aside) = (to - from, at - from);
        way.x.as_f32() * aside.y.as_f32() - way.y.as_f32() * aside.x.as_f32() > 0.
    };
    !is_joined && side(a, b, c) != side(a, b, d) && side(c, d, a) != side(c, d, b)
}

fn crossings(map: &Arrangement) -> usize {
    let count = map.links.len();
    let pairs = (0..count).flat_map(|one| (one + 1..count).map(move |other| (one, other)));
    let crossings = pairs.map(|(one, other)| {
        let (own, others) = (parts(map, one), parts(map, other));
        let pairs = own
            .iter()
            .flat_map(|part| others.iter().map(move |it| (*part, *it)));
        pairs.filter(|(part, it)| cross(*part, *it)).count()
    });
    crossings.sum()
}

#[test]
fn boxes_lie_apart_and_inside_the_map() {
    for width in WIDTHS {
        for (name, plan) in networks(width) {
            let map = arrange(&plan);
            assert_eq!(map.boxes.len(), plan.nodes.len());
            for (number, area) in map.boxes.iter().enumerate() {
                assert!(area.left() >= px(0.) && area.right() <= px(width), "{name}");
                assert!(
                    area.top() >= px(0.) && area.bottom() <= map.height,
                    "{name}"
                );
                for other in &map.boxes[number + 1..] {
                    assert!(!area.intersects(other), "{name}: {area:?} {other:?}");
                }
            }
        }
    }
}

#[test]
fn no_line_runs_behind_a_box_that_it_does_not_connect() {
    for width in WIDTHS {
        for (name, plan) in networks(width) {
            let map = arrange(&plan);
            for (number, link) in plan.links.iter().enumerate() {
                let points = &map.links[number].points;
                let [from, to] = link.ends.map(|node| map.boxes[node].center());
                assert!(is_near(points[0], from), "{name}: line {number}");
                assert!(
                    is_near(points[points.len() - 1], to),
                    "{name}: line {number}"
                );
                for (node, area) in map.boxes.iter().enumerate() {
                    if link.ends.contains(&node) || link.through == Some(node) {
                        continue;
                    }

                    let is_behind = parts(&map, number).iter().any(|part| is_on(*area, *part));
                    assert!(!is_behind, "{name}: line {number} behind box {node}");
                }
            }
        }
    }
}

#[test]
fn a_label_with_room_covers_only_its_own_line() {
    for width in WIDTHS {
        for (name, plan) in networks(width) {
            let map = arrange(&plan);
            let shown = map
                .links
                .iter()
                .enumerate()
                .filter(|(_, link)| link.has_room);
            let shown: Vec<_> = shown.map(|(number, link)| (number, link.label)).collect();
            for (number, label) in &shown {
                assert!(
                    label.left() >= px(0.) && label.right() <= px(width),
                    "{name}"
                );
                let on_box = map.boxes.iter().any(|area| area.intersects(label));
                assert!(!on_box, "{name}: label {number} on a box");
                let mut others = shown.iter().filter(|(other, _)| other != number);
                let on_label = others.any(|(_, other)| other.intersects(label));
                assert!(!on_label, "{name}: label {number} on a label");

                let own = parts(&map, *number);
                let lines = (0..map.links.len()).flat_map(|link| parts(&map, link));
                let mut others = lines.filter(|part| !own.iter().any(|it| is_same(*it, *part)));
                let on_line = others.any(|part| is_on(*label, part));
                assert!(!on_line, "{name}: label {number} on another line");
            }
        }
    }
}

#[test]
fn every_label_has_room_where_few_lines_run() {
    for width in ROOMY {
        for count in 2..=6 {
            for links in [star(count), chain(count), with_relay(count)] {
                let map = arrange(&plan(count, links.clone(), width));
                let has_room = map.links.iter().all(|link| link.has_room);
                assert!(has_room, "{width}: {links:?}");
            }
        }
    }
}

#[test]
fn lines_cross_as_little_as_they_have_to() {
    for width in ROOMY {
        for count in 2..=12 {
            for links in [star(count), chain(count)] {
                let map = arrange(&plan(count, links, width));
                assert_eq!(crossings(&map), 0, "{width}, {count} nodes");
            }
        }

        let four = arrange(&plan(4, fully_connected(4), width));
        assert_eq!(crossings(&four), 0, "{width}");
        let five = arrange(&plan(5, fully_connected(5), width));
        assert!(crossings(&five) <= 3, "{width}");
    }
}

#[test]
fn a_control_plane_node_stands_above_its_workers_where_that_costs_nothing() {
    for count in 2..=4 {
        let mut plan = plan(count, star(count), 1108.);
        for node in &mut plan.nodes[1..] {
            node.layer = Layer::Bottom;
        }

        let map = arrange(&plan);
        let top = map.boxes[0].top();
        assert!(
            map.boxes.iter().all(|area| area.top() >= top),
            "{count} nodes"
        );
    }
}

#[test]
fn the_order_of_nodes_and_connections_changes_nothing() {
    for width in WIDTHS {
        for (name, plan) in networks(width) {
            let last = plan.nodes.len() - 1;
            let mut turned = plan.clone();
            turned.nodes.reverse();
            turned.links.reverse();
            for link in &mut turned.links {
                let [from, to] = link.ends;
                link.ends = [last - to, last - from];
                link.through = link.through.map(|node| last - node);
            }

            let mut other = arrange(&turned);
            other.boxes.reverse();
            other.links.reverse();
            for link in &mut other.links {
                link.points.reverse();
            }

            assert_eq!(arrange(&plan), other, "{name}");
        }
    }
}

#[test]
fn a_point_belongs_to_the_box_there_or_to_the_line_near_it() {
    let map = arrange(&plan(2, vec![link(0, 1)], 1108.));
    let [one, other] = map.boxes[..] else {
        panic!("not two boxes");
    };
    assert_eq!(map.at(one.center()), Some(Pointed::Node(0)));
    assert_eq!(map.at(other.center()), Some(Pointed::Node(1)));

    let between = (one.center() + other.center()) * 0.5;
    assert_eq!(map.at(between), Some(Pointed::Link(0)));
    assert_eq!(
        map.at(between + point(px(3.), px(3.))),
        Some(Pointed::Link(0))
    );
    assert_eq!(map.at(between + point(px(20.), px(60.))), None);
}
