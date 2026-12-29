//! Where the agents of a map stand: each below the one that started it, and those
//! that a person started and that started nobody in rows at the foot.

use std::collections::BTreeMap;

use swarm_protocol::id::AgentId;

pub const NODE_WIDTH: f32 = 150.;
pub const NODE_HEIGHT: f32 = 118.;
pub const BUBBLE_WIDTH: f32 = 140.;
pub const BUBBLE_HEIGHT: f32 = 66.;
/// Below the name of an agent, where a line begins that would cross the name.
const UNDER: f32 = 116.;
const TOP: f32 = 30.;
const COLUMN: f32 = 190.;
const LAYER: f32 = 170.;
/// How much lower every second agent of a layer stands, so that lines pass
/// between their names.
const STEP: f32 = 50.;
const FOOT_COLUMN: f32 = 200.;
const FOOT: f32 = 180.;
const LEAST_WIDTH: f32 = 320.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    /// The middle of its top edge.
    pub x: f32,
    pub y: f32,
    /// Nobody started it, and it started others.
    pub is_root: bool,
}

impl Spot {
    pub fn icon_size(&self) -> f32 {
        if self.is_root { 56. } else { 44. }
    }

    /// The middle of its icon.
    pub fn centre(&self) -> (f32, f32) {
        (self.x, self.y + 8. + self.icon_size() / 2.)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub spots: BTreeMap<AgentId, Spot>,
    pub width: f32,
    pub height: f32,
}

/// `agents` are the ones to show, each with the one that started it. It is at
/// least as wide as `room`, and wider if the agents need it.
pub fn arrange(agents: &[(AgentId, Option<AgentId>)], room: f32) -> Layout {
    let is_there = |agent: AgentId| agents.iter().any(|(id, _)| *id == agent);
    let children = |of: AgentId| -> Vec<AgentId> {
        let children = agents.iter().filter(|(_, by)| *by == Some(of));
        children.map(|(id, _)| *id).collect()
    };
    let tops = agents
        .iter()
        .filter(|(_, by)| by.is_none_or(|by| !is_there(by)))
        .map(|(id, _)| *id);
    let (alone, roots): (Vec<_>, Vec<_>) = tops.partition(|id| children(*id).is_empty());

    let mut placing = Placing {
        children: &children,
        columns: BTreeMap::new(),
        next_column: 0.,
        lowest: 0.,
    };
    for root in &roots {
        placing.place(*root, 0, 0.);
    }

    let tree_width = placing.next_column * COLUMN;
    let width = room.max(LEAST_WIDTH).max(tree_width);
    let left = (width - tree_width) / 2. + COLUMN / 2.;
    let mut spots = BTreeMap::new();
    for (agent, (column, y)) in placing.columns {
        let spot = Spot {
            x: left + column * COLUMN,
            y: TOP + y,
            is_root: roots.contains(&agent),
        };
        spots.insert(agent, spot);
    }

    let mut foot = if roots.is_empty() {
        TOP
    } else {
        TOP + placing.lowest + FOOT
    };
    let a_row = ((width / FOOT_COLUMN) as usize).max(1);
    for row in alone.chunks(a_row) {
        let left = (width - (row.len() - 1) as f32 * FOOT_COLUMN) / 2.;
        for (at, agent) in row.iter().enumerate() {
            let spot = Spot {
                x: left + at as f32 * FOOT_COLUMN,
                y: foot,
                is_root: false,
            };
            spots.insert(*agent, spot);
        }

        foot += FOOT;
    }

    let lowest = spots.values().map(|spot| spot.y).fold(0., f32::max);
    Layout {
        spots,
        width,
        height: lowest + NODE_HEIGHT + TOP,
    }
}

struct Placing<'a, F: Fn(AgentId) -> Vec<AgentId>> {
    children: &'a F,
    /// The column of each agent, and how far down it is.
    columns: BTreeMap<AgentId, (f32, f32)>,
    next_column: f32,
    lowest: f32,
}

impl<F: Fn(AgentId) -> Vec<AgentId>> Placing<'_, F> {
    /// Places an agent above the middle of those it started, and returns its column.
    fn place(&mut self, agent: AgentId, depth: usize, step: f32) -> f32 {
        let y = depth as f32 * (LAYER + STEP) + step;
        self.lowest = self.lowest.max(y);
        self.columns.insert(agent, (0., y));
        let mut below = Vec::new();
        let mut is_low = false;
        for child in (self.children)(agent) {
            if !self.columns.contains_key(&child) {
                let step = if is_low { STEP } else { 0. };
                below.push(self.place(child, depth + 1, step));
                is_low = !is_low;
            }
        }

        let column = match (below.first(), below.last()) {
            (Some(first), Some(last)) => (first + last) / 2.,
            _ => {
                self.next_column += 1.;
                self.next_column - 1.
            }
        };
        self.columns.insert(agent, (column, y));
        column
    }
}

/// The ends of the line from an agent to one it started, which leaves the name of
/// the first one clear.
pub fn started_line(from: Spot, to: Spot) -> ((f32, f32), (f32, f32)) {
    let (start, end) = (from.centre(), to.centre());
    let under = (from.x, from.y + UNDER);
    let part = (under.1 - start.1) / (end.1 - start.1);
    let crosses_name =
        (0. ..1.).contains(&part) && ((end.0 - start.0) * part).abs() < NODE_WIDTH / 2.;
    (if crosses_name { under } else { start }, end)
}

/// How a talk between two agents is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve {
    /// What the curve bends towards.
    pub bend: (f32, f32),
    /// The top left corner of the bubble with what was said.
    pub bubble: (f32, f32),
}

/// Bends a talk away from the agents, so that its bubble covers as little of them
/// and of the bubbles before it as it can.
pub fn curve(layout: &Layout, from: Spot, to: Spot, bubbles: &[Curve]) -> Curve {
    let (start, end) = (from.centre(), to.centre());
    let middle = ((start.0 + end.0) / 2., (start.1 + end.1) / 2.);
    let along = (end.0 - start.0, end.1 - start.1);
    let length = along.0.hypot(along.1).max(1.);
    let across = (-along.1 / length, along.0 / length);
    let candidates = [70., -70., 120., -120., 180., -180.].map(|far: f32| {
        let bend = (middle.0 + across.0 * far, middle.1 + across.1 * far);
        let top = (
            middle.0 + across.0 * far / 2.,
            middle.1 + across.1 * far / 2.,
        );
        let left = top.0 + across.0 * far.signum() * BUBBLE_WIDTH / 2. - BUBBLE_WIDTH / 2.;
        let above = top.1 + across.1 * far.signum() * BUBBLE_HEIGHT / 2. - BUBBLE_HEIGHT / 2.;
        let bubble = (
            left.clamp(0., (layout.width - BUBBLE_WIDTH).max(0.)),
            above.max(0.),
        );
        Curve { bend, bubble }
    });
    let covers = |curve: &Curve| {
        let spots = layout.spots.values().map(|spot| {
            let corner = (spot.x - NODE_WIDTH / 2., spot.y);
            shared(curve.bubble, corner, (NODE_WIDTH, NODE_HEIGHT))
        });
        let bubbles = bubbles
            .iter()
            .map(|other| shared(curve.bubble, other.bubble, (BUBBLE_WIDTH, BUBBLE_HEIGHT)));
        spots.chain(bubbles).sum::<f32>()
    };
    let least = candidates
        .iter()
        .min_by(|one, other| covers(one).total_cmp(&covers(other)));
    *least.unwrap_or(&candidates[0])
}

/// The area that a bubble and a box of this size have in common.
fn shared(bubble: (f32, f32), corner: (f32, f32), size: (f32, f32)) -> f32 {
    let overlap = |start: f32, length: f32, other: f32, other_length: f32| {
        ((start + length).min(other + other_length) - start.max(other)).max(0.)
    };
    overlap(bubble.0, BUBBLE_WIDTH, corner.0, size.0)
        * overlap(bubble.1, BUBBLE_HEIGHT, corner.1, size.1)
}
