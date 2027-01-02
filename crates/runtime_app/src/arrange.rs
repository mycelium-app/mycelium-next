//! Finds places for the boxes of the Network map, ways for the lines between them, and
//! room for what is written on the lines. It knows nothing about what they stand for.
//!
//! The same boxes and lines give the same map, in whatever order they are given.

use std::{cmp::Reverse, collections::BTreeSet};

use gpui_kit::{Bounds, Pixels, Point, point, px, size};

const WIDEST_MAP: f32 = 1200.;
const WIDEST_BOX: f32 = 212.;
/// Boxes do not get narrower than this to make room for another column.
const NARROWEST_BOX: f32 = 146.;
const LEAST_BETWEEN: f32 = 40.;
const MOST_BETWEEN: f32 = 130.;
const BETWEEN_ROWS: f32 = 76.;
const MOST_COLUMNS: u8 = 3;
/// Up to here boxes stand in fewer columns if that gives the labels between them room.
const FEW_BOXES: usize = 8;
const SIDE: f32 = 12.;
const TOP: f32 = 16.;

/// The least room between a line and a box that it does not belong to.
const CLEARANCE: f32 = 7.;
/// How far from a box a line may bend. The second is for lines that share a corner.
const BENDS: [f32; 2] = [10., 18.];
/// What a bend costs, in pixels of a longer way, and what it costs where others bend.
const BEND: f32 = 20.;
const SHARED_BEND: f32 = 60.;

const ROOM_AROUND_LABEL: f32 = 3.;
/// How far a label slides at a time.
const SLIDE: f32 = 8.;
/// How near the pointer has to be to a line.
const NEAR: f32 = 6.;

/// How many orders of the boxes the search starts from.
const STARTS: usize = 8;
/// Ends the search in a network that is far larger than people have.
const MOST_WORK: usize = 4_000_000;

/// Which boxes stand above others, where that costs no crossing and no longer line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    Top,
    Middle,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Node {
    pub layer: Layer,
    /// Tells the boxes of a layer apart. It stays the same for as long as the box is there.
    pub key: String,
}

/// A line between two boxes, by their places in the list.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub ends: [usize; 2],
    /// The box on its way.
    pub through: Option<usize>,
    /// The widest that its label gets.
    pub label: Pixels,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub nodes: Vec<Node>,
    /// No more than one between two boxes.
    pub links: Vec<Link>,
    pub width: Pixels,
    /// That of the tallest box.
    pub box_height: Pixels,
    pub label_height: Pixels,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Arrangement {
    /// In the order of the plan.
    pub boxes: Vec<Bounds<Pixels>>,
    /// In the order of the plan, each from one end to the other.
    pub links: Vec<Route>,
    pub height: Pixels,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    /// From the middle of one box to that of the other, with every bend. The boxes at the
    /// ends, and the one on its way, cover a part of it.
    pub points: Vec<Point<Pixels>>,
    pub label: Bounds<Pixels>,
    /// Whether the label covers nothing but its own line.
    pub has_room: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointed {
    Node(usize),
    Link(usize),
}

impl Arrangement {
    /// The box at this point, or else the line near it, by their places in the plan.
    pub fn at(&self, at: Point<Pixels>) -> Option<Pointed> {
        let node = self.boxes.iter().position(|area| area.contains(&at));
        if let Some(node) = node {
            return Some(Pointed::Node(node));
        }

        let at = plain(at);
        let distances = self.links.iter().enumerate().map(|(place, link)| {
            let points: Vec<Spot> = link.points.iter().copied().map(plain).collect();
            let parts = points.windows(2);
            let distances = parts.map(|part| distance_to(at, part[0], part[1]));
            (place, distances.fold(f32::INFINITY, f32::min))
        });
        let nearest = distances.min_by(|(_, one), (_, other)| one.total_cmp(other));
        nearest
            .filter(|(_, distance)| *distance <= NEAR)
            .map(|(place, _)| Pointed::Link(place))
    }
}

pub fn arrange(plan: &Plan) -> Arrangement {
    let mut order: Vec<usize> = (0..plan.nodes.len()).collect();
    order.sort_by_key(|node| &plan.nodes[*node]);
    let mut rank_of = vec![0; order.len()];
    for (rank, node) in order.iter().enumerate() {
        rank_of[*node] = rank;
    }

    let ties: Vec<Tie> = plan
        .links
        .iter()
        .map(|link| Tie {
            ends: link.ends.map(|end| rank_of[end]),
            through: link.through.map(|node| rank_of[node]),
            label: link.label.as_f32(),
        })
        .collect();
    let legs: BTreeSet<Leg> = ties.iter().flat_map(Tie::legs).collect();
    let legs: Vec<Leg> = legs.into_iter().collect();
    let layers: Vec<Layer> = order.iter().map(|node| plan.nodes[*node].layer).collect();

    let grid = Grid::new(plan, &ties);
    let spots = grid.places(&layers, &legs);
    let areas: Vec<Area> = spots
        .iter()
        .map(|spot| Area::around(*spot, grid.box_width, grid.box_height))
        .collect();
    let ways = Ways::new(&spots, &areas, plan.width.as_f32()).of(&legs);
    let labels = Labels {
        areas: &areas,
        legs: &legs,
        ways: &ways,
        width: plan.width.as_f32(),
        height: plan.label_height.as_f32(),
    };
    let labels = labels.of(&ties);

    let way_of = |from: usize, to: usize| -> Vec<Spot> {
        let leg = legs.binary_search(&leg_of(from, to));
        let mut way = leg.map(|leg| ways[leg].clone()).unwrap_or_default();
        if from > to {
            way.reverse();
        }

        way
    };
    let links = ties.iter().zip(labels).map(|(tie, (label, has_room))| {
        let [from, to] = tie.ends;
        let way = match tie.through {
            None => way_of(from, to),
            Some(through) => {
                let rest = way_of(through, to).into_iter().skip(1);
                way_of(from, through).into_iter().chain(rest).collect()
            }
        };
        Route {
            points: way.into_iter().map(|spot| spot.map(px)).collect(),
            label: label.bounds(),
            has_room,
        }
    });
    let lowest = areas.iter().map(|area| area.bottom).fold(0., f32::max);
    Arrangement {
        boxes: rank_of.iter().map(|rank| areas[*rank].bounds()).collect(),
        links: links.collect(),
        height: px(lowest + TOP),
    }
}

type Spot = Point<f32>;
/// Two boxes with a line between them, the first one before the second.
type Leg = (usize, usize);

fn leg_of(one: usize, other: usize) -> Leg {
    (one.min(other), one.max(other))
}

fn plain(spot: Point<Pixels>) -> Spot {
    spot.map(Pixels::as_f32)
}

/// A [`Link`] between boxes in the order that does not depend on the plan.
struct Tie {
    ends: [usize; 2],
    through: Option<usize>,
    label: f32,
}

impl Tie {
    fn legs(&self) -> Vec<Leg> {
        let [from, to] = self.ends;
        match self.through {
            None => vec![leg_of(from, to)],
            Some(through) => vec![leg_of(from, through), leg_of(through, to)],
        }
    }

    fn touches(&self, other: &Self) -> bool {
        let own = self.ends.into_iter().chain(self.through);
        let mut shared = own.filter(|end| other.ends.contains(end) || other.through == Some(*end));
        shared.next().is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Area {
    fn around(middle: Spot, width: f32, height: f32) -> Self {
        Self {
            left: middle.x - width / 2.,
            top: middle.y - height / 2.,
            right: middle.x + width / 2.,
            bottom: middle.y + height / 2.,
        }
    }

    fn grown(self, by: f32) -> Self {
        Self {
            left: self.left - by,
            top: self.top - by,
            right: self.right + by,
            bottom: self.bottom + by,
        }
    }

    fn corners(self) -> [Spot; 4] {
        [
            point(self.left, self.top),
            point(self.right, self.top),
            point(self.left, self.bottom),
            point(self.right, self.bottom),
        ]
    }

    fn holds(self, spot: Spot) -> bool {
        let is_beside = spot.x <= self.left || spot.x >= self.right;
        let is_apart = spot.y <= self.top || spot.y >= self.bottom;
        !is_beside && !is_apart
    }

    fn overlaps(self, other: Self) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }

    /// Whether the line between the two points runs through it.
    fn is_on(self, from: Spot, to: Spot) -> bool {
        let (mut enters, mut leaves) = (0_f32, 1_f32);
        for (start, way, low, high) in [
            (from.x, to.x - from.x, self.left, self.right),
            (from.y, to.y - from.y, self.top, self.bottom),
        ] {
            if way.abs() < 0.001 {
                if start <= low || start >= high {
                    return false;
                }

                continue;
            }

            let (one, other) = ((low - start) / way, (high - start) / way);
            enters = enters.max(one.min(other));
            leaves = leaves.min(one.max(other));
        }

        enters < leaves
    }

    fn bounds(self) -> Bounds<Pixels> {
        let extent = size(px(self.right - self.left), px(self.bottom - self.top));
        Bounds::new(point(px(self.left), px(self.top)), extent)
    }
}

fn distance(from: Spot, to: Spot) -> f32 {
    (to.x - from.x).hypot(to.y - from.y)
}

fn distance_to(spot: Spot, from: Spot, to: Spot) -> f32 {
    let (x, y) = (to.x - from.x, to.y - from.y);
    let length = x * x + y * y;
    if length == 0. {
        return distance(spot, from);
    }

    let along = ((spot.x - from.x) * x + (spot.y - from.y) * y) / length;
    let along = along.clamp(0., 1.);
    distance(spot, point(from.x + along * x, from.y + along * y))
}

fn cross(from: Spot, to: Spot, other_from: Spot, other_to: Spot) -> bool {
    let side = |from: Spot, to: Spot, spot: Spot| {
        (to.x - from.x) * (spot.y - from.y) - (to.y - from.y) * (spot.x - from.x) > 0.
    };
    side(from, to, other_from) != side(from, to, other_to)
        && side(other_from, other_to, from) != side(other_from, other_to, to)
}

/// A set of small numbers, which counts quickly what it shares with another.
#[derive(Clone)]
struct Numbers(Vec<u64>);

impl Numbers {
    fn below(most: usize) -> Self {
        Self(vec![0; most.div_ceil(64)])
    }

    fn add(&mut self, number: usize) {
        self.0[number / 64] |= 1 << (number % 64);
    }

    fn shared_with(&self, other: &Self) -> u32 {
        let both = self.0.iter().zip(&other.0);
        both.map(|(one, other)| (one & other).count_ones()).sum()
    }
}

/// A place for a box. Half a column lies between two places beside each other.
#[derive(Clone, Copy)]
struct Slot {
    row: u16,
    half_column: u16,
}

/// What a way to place the boxes is worth. The first part counts most.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Cost {
    /// Lines that cross, and boxes in the way of a line.
    conflicts: u32,
    /// In hundredths of the way to the next box.
    length: u32,
    upside_down: u32,
    spread: u32,
}

/// The places for boxes, and what a line between two of them meets.
struct Grid {
    columns: u16,
    rows: u16,
    box_width: f32,
    box_height: f32,
    step: f32,
    map_width: f32,
    slots: Vec<Slot>,
}

impl Grid {
    fn new(plan: &Plan, ties: &[Tie]) -> Self {
        let width = plan.width.as_f32();
        let room = width.min(WIDEST_MAP) - 2. * SIDE;
        let between = |columns: u8, box_width: f32| {
            let columns = f32::from(columns);
            (room - columns * box_width) / (columns - 1.)
        };
        let label = ties.iter().map(|tie| tie.label).fold(0., f32::max);
        let label = label + 2. * ROOM_AROUND_LABEL;
        let fits = |columns: &u8| between(*columns, NARROWEST_BOX) >= LEAST_BETWEEN;
        let mut columns = (2..=MOST_COLUMNS).rev().find(fits).unwrap_or(1);
        let is_tight = columns > 2 && between(columns, NARROWEST_BOX) < label;
        if is_tight && plan.nodes.len() <= FEW_BOXES {
            columns -= 1;
        }

        let count = f32::from(columns);
        let wanted = if between(columns, NARROWEST_BOX) < label {
            LEAST_BETWEEN
        } else {
            label.clamp(LEAST_BETWEEN, MOST_BETWEEN)
        };
        let box_width = (room - (count - 1.) * wanted) / count;
        let box_width = box_width.clamp(120., WIDEST_BOX);
        let gap = match columns {
            1 => 0.,
            _ => between(columns, box_width).clamp(LEAST_BETWEEN, MOST_BETWEEN),
        };
        let full_rows = plan.nodes.len().div_ceil(usize::from(columns));
        let full_rows = u16::try_from(full_rows).unwrap_or(u16::MAX - 1);
        let rows = match columns {
            1 => full_rows,
            _ => full_rows + 1,
        };
        let columns = u16::from(columns);
        let slots = (0..rows).flat_map(|row| {
            let places = 0..2 * columns - 1;
            places.map(move |half_column| Slot { row, half_column })
        });
        Self {
            columns,
            rows,
            box_width,
            box_height: plan.box_height.as_f32(),
            step: box_width + gap,
            map_width: width,
            slots: slots.collect(),
        }
    }

    fn middle_of(&self, slot: Slot) -> Spot {
        point(
            f32::from(slot.half_column) * self.step / 2.,
            f32::from(slot.row) * (self.box_height + BETWEEN_ROWS),
        )
    }

    fn slot_at(&self, row: u16, half_column: u16) -> usize {
        usize::from(row) * usize::from(2 * self.columns - 1) + usize::from(half_column)
    }

    /// The middle of each box.
    fn places(&self, layers: &[Layer], legs: &[Leg]) -> Vec<Spot> {
        let slots = Search::new(self, layers, legs).best();
        let spots: Vec<Spot> = slots
            .iter()
            .map(|slot| self.middle_of(self.slots[*slot]))
            .collect();
        let left = spots
            .iter()
            .map(|spot| spot.x)
            .fold(f32::INFINITY, f32::min);
        let right = spots.iter().map(|spot| spot.x).fold(0., f32::max);
        let top = spots
            .iter()
            .map(|spot| spot.y)
            .fold(f32::INFINITY, f32::min);
        let aside = (self.map_width - left - right) / 2.;
        let down = TOP + self.box_height / 2. - top;
        let spots = spots.into_iter();
        spots
            .map(|spot| point(spot.x + aside, spot.y + down))
            .collect()
    }
}

/// Moves and swaps boxes for as long as that makes the map better.
struct Search<'a> {
    grid: &'a Grid,
    layers: &'a [Layer],
    legs: &'a [Leg],
    /// For two slots, the slots whose box a line between them would run behind.
    behind: Vec<Numbers>,
    /// For two slots, the pairs of slots whose line would cross theirs.
    crossing: Vec<Numbers>,
    lengths: Vec<u32>,
    work: usize,
}

impl<'a> Search<'a> {
    fn new(grid: &'a Grid, layers: &'a [Layer], legs: &'a [Leg]) -> Self {
        let count = grid.slots.len();
        let middles: Vec<Spot> = grid
            .slots
            .iter()
            .map(|slot| grid.middle_of(*slot))
            .collect();
        let areas: Vec<Area> = middles
            .iter()
            .map(|middle| Area::around(*middle, grid.box_width, grid.box_height).grown(CLEARANCE))
            .collect();
        let pairs: Vec<Leg> = (0..count)
            .flat_map(|one| (one + 1..count).map(move |other| (one, other)))
            .collect();
        let mut behind = vec![Numbers::below(count); pairs.len()];
        let mut crossing = vec![Numbers::below(pairs.len()); pairs.len()];
        for (number, (from, to)) in pairs.iter().enumerate() {
            let (start, end) = (middles[*from], middles[*to]);
            for (slot, area) in areas.iter().enumerate() {
                if slot != *from && slot != *to && area.is_on(start, end) {
                    behind[number].add(slot);
                }
            }

            for (other, (other_from, other_to)) in pairs.iter().enumerate().skip(number + 1) {
                let ends = [*from, *to];
                let is_joined = ends.contains(other_from) || ends.contains(other_to);
                if !is_joined && cross(start, end, middles[*other_from], middles[*other_to]) {
                    crossing[number].add(other);
                    crossing[other].add(number);
                }
            }
        }

        let lengths = pairs.iter().map(|(from, to)| {
            let (from, to) = (grid.slots[*from], grid.slots[*to]);
            let across = u32::from(from.half_column.abs_diff(to.half_column)) * 50;
            let down = u32::from(from.row.abs_diff(to.row)) * 100;
            (across * across + down * down).isqrt()
        });
        Self {
            grid,
            layers,
            legs,
            behind,
            crossing,
            lengths: lengths.collect(),
            work: 0,
        }
    }

    /// The slot of each box.
    fn best(mut self) -> Vec<usize> {
        let count = self.layers.len();
        let in_order: Vec<usize> = (0..count).collect();
        let mut by_lines = in_order.clone();
        by_lines.sort_by_key(|node| {
            let legs = self.legs.iter();
            Reverse(
                legs.filter(|(one, other)| one == node || other == node)
                    .count(),
            )
        });
        let mut starts = vec![in_order.clone(), by_lines];
        starts.extend((1..count).map(|first| {
            let (before, from) = in_order.split_at(first);
            [from, before].concat()
        }));
        starts.truncate(STARTS);

        let full: Vec<usize> = (0..self.grid.rows)
            .flat_map(|row| (0..self.grid.columns).map(move |column| (row, 2 * column)))
            .map(|(row, half_column)| self.grid.slot_at(row, half_column))
            .collect();
        let mut best: Option<(Cost, Vec<usize>)> = None;
        let mut keep = |found: (Cost, Vec<usize>)| match &best {
            Some((cost, _)) if *cost <= found.0 => {}
            _ => best = Some(found),
        };
        for order in starts {
            let mut slots = vec![0; count];
            for (node, slot) in order.into_iter().zip(&full) {
                slots[node] = *slot;
            }

            let found = self.improved(slots);
            let turned = self.turned_over(&found.1);
            keep(found);
            keep(self.improved(turned));
        }

        best.map(|(_, slots)| slots).unwrap_or_default()
    }

    fn turned_over(&self, slots: &[usize]) -> Vec<usize> {
        let slots = slots.iter().map(|slot| self.grid.slots[*slot]);
        slots
            .map(|slot| {
                self.grid
                    .slot_at(self.grid.rows - 1 - slot.row, slot.half_column)
            })
            .collect()
    }

    fn improved(&mut self, mut slots: Vec<usize>) -> (Cost, Vec<usize>) {
        let mut cost = self.cost(&slots);
        loop {
            let before = cost;
            for node in 0..slots.len() {
                for slot in 0..self.grid.slots.len() {
                    let Some(moved) = self.moved(&slots, node, slot) else {
                        continue;
                    };
                    if self.work > MOST_WORK {
                        return (cost, slots);
                    }

                    let now = self.cost(&moved);
                    if now < cost {
                        (cost, slots) = (now, moved);
                    }
                }
            }

            if cost == before {
                return (cost, slots);
            }
        }
    }

    /// With the box in this slot, and the one that was there in its place. `None` if a box
    /// beside it leaves no room.
    fn moved(&self, slots: &[usize], node: usize, slot: usize) -> Option<Vec<usize>> {
        let mut moved = slots.to_vec();
        if let Some(other) = slots.iter().position(|taken| *taken == slot) {
            moved.swap(node, other);
            return (node < other).then_some(moved);
        }

        let to = self.grid.slots[slot];
        let others = slots.iter().enumerate().filter(|(other, _)| *other != node);
        let mut others = others.map(|(_, slot)| self.grid.slots[*slot]);
        let is_tight = others
            .any(|other| other.row == to.row && other.half_column.abs_diff(to.half_column) < 2);
        moved[node] = slot;
        (!is_tight).then_some(moved)
    }

    fn cost(&mut self, slots: &[usize]) -> Cost {
        let count = self.grid.slots.len();
        let pair_of = |(one, other): &Leg| {
            let (one, other) = leg_of(slots[*one], slots[*other]);
            one * (2 * count - one - 1) / 2 + other - one - 1
        };
        let pairs: Vec<usize> = self.legs.iter().map(pair_of).collect();
        let mut drawn = Numbers::below(self.lengths.len());
        for pair in &pairs {
            drawn.add(*pair);
        }

        let mut taken = Numbers::below(count);
        for slot in slots {
            taken.add(*slot);
        }

        self.work += (pairs.len() + 1) * (drawn.0.len() + slots.len());
        let crossings = pairs
            .iter()
            .map(|pair| self.crossing[*pair].shared_with(&drawn));
        let hidden = pairs
            .iter()
            .map(|pair| self.behind[*pair].shared_with(&taken));
        let placed = slots.iter().map(|slot| self.grid.slots[*slot]);
        let placed: Vec<(Slot, Layer)> = placed.zip(self.layers.iter().copied()).collect();
        let upside_down = placed.iter().map(|(upper, layer)| {
            let above = placed
                .iter()
                .filter(|(other, of)| of < layer && other.row > upper.row);
            u32::try_from(above.count()).unwrap_or(u32::MAX)
        });
        let spread = placed.iter().map(|(slot, _)| {
            let aside = slot.half_column.abs_diff(self.grid.columns - 1);
            u32::from(slot.row) * 100 + u32::from(aside)
        });
        Cost {
            conflicts: crossings.sum::<u32>() / 2 + hidden.sum::<u32>(),
            length: pairs.iter().map(|pair| self.lengths[*pair]).sum(),
            upside_down: upside_down.sum(),
            spread: spread.sum(),
        }
    }
}

/// Finds a way for each line that runs behind no other box.
struct Ways {
    /// The middles of the boxes, and then the places where a line may bend.
    spots: Vec<Spot>,
    boxes: usize,
    areas: Vec<Area>,
    /// For each two of the spots, whether the line between them is free, once that is known.
    free: Vec<Option<bool>>,
}

impl Ways {
    fn new(middles: &[Spot], areas: &[Area], width: f32) -> Self {
        let areas: Vec<Area> = areas.iter().map(|area| area.grown(CLEARANCE)).collect();
        let corners = BENDS.iter().flat_map(|distance| {
            let areas = areas.iter();
            areas.flat_map(move |area| area.grown(distance - CLEARANCE).corners())
        });
        let free = corners.filter(|spot| {
            let is_inside = spot.x > 1. && spot.x < width - 1. && spot.y > 1.;
            is_inside && !areas.iter().any(|area| area.holds(*spot))
        });
        let spots: Vec<Spot> = middles.iter().copied().chain(free).collect();
        Self {
            free: vec![None; spots.len() * spots.len()],
            spots,
            boxes: middles.len(),
            areas,
        }
    }

    fn of(mut self, legs: &[Leg]) -> Vec<Vec<Spot>> {
        let mut bends = vec![0_u16; self.spots.len()];
        let mut ways = Vec::new();
        for (from, to) in legs {
            let way = if self.is_free(*from, *to) {
                None
            } else {
                self.around(*from, *to, &bends)
            };
            let way = way.unwrap_or_else(|| vec![*from, *to]);
            for spot in &way {
                bends[*spot] += 1;
            }

            ways.push(way.into_iter().map(|spot| self.spots[spot]).collect());
        }

        ways
    }

    fn is_free(&mut self, from: usize, to: usize) -> bool {
        let (one, other) = leg_of(from, to);
        let number = one * self.spots.len() + other;
        if let Some(is_free) = self.free[number] {
            return is_free;
        }

        let areas = self.areas.iter().enumerate();
        let mut others = areas.filter(|(number, _)| *number != from && *number != to);
        let is_free = !others.any(|(_, area)| area.is_on(self.spots[from], self.spots[to]));
        self.free[number] = Some(is_free);
        is_free
    }

    /// The shortest way with few bends, and few where others bend.
    fn around(&mut self, from: usize, to: usize, bends: &[u16]) -> Option<Vec<usize>> {
        let count = self.spots.len();
        let mut lengths = vec![f32::INFINITY; count];
        let mut before = vec![from; count];
        let mut left: BTreeSet<usize> = (self.boxes..count).chain([from, to]).collect();
        lengths[from] = 0.;
        loop {
            let nearest = left.iter().copied();
            let nearest = nearest.min_by(|one, other| lengths[*one].total_cmp(&lengths[*other]))?;
            if lengths[nearest].is_infinite() {
                return None;
            }

            if nearest == to {
                break;
            }

            left.remove(&nearest);
            for next in &left {
                let bend = match *next {
                    next if next < self.boxes => 0.,
                    next => BEND + SHARED_BEND * f32::from(bends[next]),
                };
                let way = distance(self.spots[nearest], self.spots[*next]);
                let length = lengths[nearest] + way + bend;
                if length < lengths[*next] && self.is_free(nearest, *next) {
                    lengths[*next] = length;
                    before[*next] = nearest;
                }
            }
        }

        let mut way = vec![to];
        while let Some(spot) = way.last().copied().filter(|spot| *spot != from) {
            way.push(before[spot]);
        }

        way.reverse();
        Some(way)
    }
}

/// Slides each label along its own line to a place where it covers nothing else.
struct Labels<'a> {
    areas: &'a [Area],
    legs: &'a [Leg],
    ways: &'a [Vec<Spot>],
    width: f32,
    height: f32,
}

impl Labels<'_> {
    /// Each with whether it has room.
    fn of(&self, ties: &[Tie]) -> Vec<(Area, bool)> {
        let mut order: Vec<usize> = (0..ties.len()).collect();
        let length = |tie: &Tie| {
            tie.legs()
                .iter()
                .map(|leg| length_of(self.way(*leg)))
                .sum::<f32>()
        };
        let lengths: Vec<f32> = ties.iter().map(length).collect();
        order.sort_by(|one, other| {
            let by_length = lengths[*one].total_cmp(&lengths[*other]);
            by_length.then_with(|| ties[*one].legs().cmp(&ties[*other].legs()))
        });

        let mut shown: Vec<Area> = Vec::new();
        let mut placed: Vec<Option<(Area, bool)>> = vec![None; ties.len()];
        for number in &order {
            let places = self.places(&ties[*number], ties);
            let mut free = places.iter().filter(|place| {
                self.is_clear(**place, &shown) && !self.is_on_another(**place, &ties[*number])
            });
            if let Some(place) = free.next() {
                shown.push(*place);
                placed[*number] = Some((*place, true));
            }
        }

        for number in order {
            if placed[number].is_some() {
                continue;
            }

            let tie = &ties[number];
            let beside = ties.iter().zip(&placed).filter_map(|(other, place)| {
                let (place, has_room) = place.as_ref()?;
                (*has_room || tie.touches(other)).then_some(*place)
            });
            let beside: Vec<Area> = beside.collect();
            let places = self.places(tie, ties);
            let mut clear = places
                .iter()
                .filter(|place| self.is_clear(**place, &beside));
            let place = clear.next().or(places.first()).copied();
            placed[number] = place.map(|place| (place, false));
        }

        let nowhere = Area::around(point(0., 0.), 0., 0.);
        let placed = placed.into_iter();
        placed
            .map(|place| place.unwrap_or((nowhere, false)))
            .collect()
    }

    fn way(&self, leg: Leg) -> &[Spot] {
        match self.legs.binary_search(&leg) {
            Ok(number) => &self.ways[number],
            Err(_) => &[],
        }
    }

    /// From the middle of a line outwards, and on a part that it shares with no other line
    /// first.
    fn places(&self, tie: &Tie, ties: &[Tie]) -> Vec<Area> {
        let mut legs = tie.legs();
        legs.sort_by_key(|leg| {
            let sharing = ties.iter().filter(|tie| tie.legs().contains(leg));
            (sharing.count(), *leg)
        });
        let places = legs.into_iter().flat_map(|leg| {
            let way = self.way(leg);
            let middle = length_of(way) / 2.;
            let steps = (0_u16..).map(|step| f32::from(step) * SLIDE);
            let steps = steps.take_while(move |aside| *aside <= middle);
            let along = steps.flat_map(move |aside| [middle + aside, middle - aside]);
            along.filter_map(move |along| spot_on(way, along))
        });
        let half = tie.label / 2.;
        let places = places.map(|spot| {
            let middle = spot.x.min(self.width - half).max(half);
            Area::around(point(middle, spot.y), tie.label, self.height)
        });
        places.collect()
    }

    fn is_clear(&self, place: Area, labels: &[Area]) -> bool {
        let place = place.grown(ROOM_AROUND_LABEL);
        let mut others = self.areas.iter().chain(labels);
        !others.any(|other| other.overlaps(place))
    }

    fn is_on_another(&self, place: Area, tie: &Tie) -> bool {
        let place = place.grown(ROOM_AROUND_LABEL);
        let own = tie.legs();
        let others = self.legs.iter().zip(self.ways);
        let mut others = others.filter(|(leg, _)| !own.contains(leg));
        others.any(|(_, way)| way.windows(2).any(|part| place.is_on(part[0], part[1])))
    }
}

fn length_of(way: &[Spot]) -> f32 {
    way.windows(2).map(|part| distance(part[0], part[1])).sum()
}

/// The point this far along a way.
fn spot_on(way: &[Spot], mut along: f32) -> Option<Spot> {
    for part in way.windows(2) {
        let (from, to) = (part[0], part[1]);
        let length = distance(from, to);
        if along <= length && length > 0. {
            let share = along / length;
            let (x, y) = (to.x - from.x, to.y - from.y);
            return Some(point(from.x + x * share, from.y + y * share));
        }

        along -= length;
    }

    way.last().copied()
}
