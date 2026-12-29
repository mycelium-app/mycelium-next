//! Boxes and the lines between them. It knows nothing about what they stand for.

use gpui_kit::*;

use ui_appearance::palette;

const TOP: f32 = 16.;
const WIDEST_BOX: f32 = 198.;
const WIDEST_MAP: f32 = 1200.;
/// The least room beside a box, in which the time of a connection still shows.
const BETWEEN_BOXES: f32 = 40.;
const BETWEEN_ROWS: f32 = 184.;
/// How far a box steps out of its row, so that lines within the row show.
const STEP_UP: f32 = 80.;
const LINK: Pixels = px(1.5);
/// From the tip of an arrow to where its line ends.
const TIP: Pixels = px(2.);
const ARROW: Pixels = px(6.);
const HALF_ARROW: Pixels = px(4.);
/// How far a link to the same column goes around.
const AROUND: Pixels = px(26.);

/// Where a box belongs. Those of one layer keep their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Top,
    Middle,
    Bottom,
    /// At the bottom, with lines to boxes beside it.
    BottomBetween,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Arrangement {
    /// The top left corner of each box, in the order they were given.
    pub places: Vec<Point<Pixels>>,
    pub box_width: Pixels,
    pub height: Pixels,
}

struct Row {
    /// The box, and its column from 0 at the left to 2 at the right.
    boxes: Vec<(usize, f32)>,
}

/// Finds a place for each box in a map of this width. `box_height` is that of
/// the tallest.
pub fn arrange(layers: &[Layer], width: Pixels, box_height: Pixels) -> Arrangement {
    let width = width.as_f32();
    let map = width.min(WIDEST_MAP);
    let margin = ((map - 3. * WIDEST_BOX - 2. * BETWEEN_BOXES) / 2.).clamp(12., 56.);
    let box_width = ((map - 2. * margin - 2. * BETWEEN_BOXES) / 3.).clamp(120., WIDEST_BOX);
    let left = (width - map) / 2. + margin;
    let step = (map - 2. * margin - box_width) / 2.;

    let mut places = vec![point(px(0.), px(0.)); layers.len()];
    let mut top = TOP;
    let mut bottom = TOP;
    for row in rows(layers) {
        let steps_up = |id: usize, column: f32| {
            row.boxes.len() == 3 && column != 1. && layers[id] == Layer::BottomBetween
        };
        if row.boxes.iter().any(|(id, column)| steps_up(*id, *column)) {
            top += STEP_UP;
        }

        for (id, column) in &row.boxes {
            let up = if steps_up(*id, *column) { STEP_UP } else { 0. };
            places[*id] = point(px(left + column * step), px(top - up));
        }

        bottom = top + box_height.as_f32() + TOP;
        top += BETWEEN_ROWS;
    }

    Arrangement {
        places,
        box_width: px(box_width),
        height: px(bottom),
    }
}

fn rows(layers: &[Layer]) -> Vec<Row> {
    let of = |wanted: &[Layer]| -> Vec<usize> {
        let ids = 0..layers.len();
        ids.filter(|id| wanted.contains(&layers[*id])).collect()
    };
    let mut rows = Vec::new();
    for layer in [Layer::Top, Layer::Middle] {
        for boxes in of(&[layer]).chunks(3) {
            rows.push(full_row(boxes, [0., 1., 2.]));
        }
    }

    let bottom = of(&[Layer::Bottom, Layer::BottomBetween]);
    let mut rest = bottom.as_slice();
    let mut is_shifted = false;
    while !rest.is_empty() {
        let most = if is_shifted { 2 } else { 3 };
        let (boxes, others) = rest.split_at(most.min(rest.len()));
        rows.push(if is_shifted {
            let columns = [0.5, 1.5];
            let boxes = boxes.iter().copied().zip(columns).collect();
            Row { boxes }
        } else {
            full_row(boxes, [1., 2., 0.])
        });
        rest = others;
        is_shifted = !is_shifted;
    }

    rows
}

/// One box is in the middle and two are at the sides. `columns` is for three.
fn full_row(boxes: &[usize], columns: [f32; 3]) -> Row {
    let columns = match boxes.len() {
        1 => [1.; 3],
        2 => [0., 2., 2.],
        _ => columns,
    };
    Row {
        boxes: boxes.iter().copied().zip(columns).collect(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub from: Point<Pixels>,
    pub to: Point<Pixels>,
    pub colour: Hsla,
    pub width: Pixels,
}

/// Draws the lines over the whole of its parent, whose top left corner they
/// are measured from.
pub fn lines(lines: Vec<Line>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            for line in lines {
                let mut path = PathBuilder::stroke(line.width);
                path.move_to(bounds.origin + line.from);
                path.line_to(bounds.origin + line.to);
                if let Ok(path) = path.build() {
                    window.paint_path(path, line.colour);
                }
            }
        },
    )
    .absolute()
    .size_full()
}

/// The places of two boxes in the list that is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub from: usize,
    pub to: usize,
}

/// Draws each box at its place, with the links between them.
pub fn diagram(
    size: Size<Pixels>,
    boxes: Vec<(Bounds<Pixels>, AnyElement)>,
    links: &[Link],
) -> impl IntoElement + use<> {
    let ends: Vec<(Bounds<Pixels>, Bounds<Pixels>)> = links
        .iter()
        .filter_map(|link| Some((boxes.get(link.from)?.0, boxes.get(link.to)?.0)))
        .collect();
    let lines = canvas(
        |_, _, _| {},
        move |area, (), window, cx| {
            for (from, to) in &ends {
                draw_link(area.origin, *from, *to, window, cx);
            }
        },
    )
    .absolute()
    .size_full();
    div()
        .relative()
        .flex_none()
        .w(size.width)
        .h(size.height)
        .child(lines)
        .children(boxes.into_iter().map(|(place, content)| {
            div()
                .absolute()
                .left(place.origin.x)
                .top(place.origin.y)
                .w(place.size.width)
                .h(place.size.height)
                .child(content)
        }))
}

fn draw_link(
    origin: Point<Pixels>,
    from: Bounds<Pixels>,
    to: Bounds<Pixels>,
    window: &mut Window,
    cx: &App,
) {
    let colours = *palette(cx);
    let start = origin + point(from.right(), from.center().y);
    let goes_right = to.left() > from.right();
    let (edge, back) = if goes_right {
        (to.left(), px(-1.))
    } else {
        (to.right(), px(1.))
    };
    let tip = origin + point(edge, to.center().y) + point(back * TIP.as_f32(), px(0.));
    let bend = if goes_right {
        start.x + (tip.x - start.x) / 2.
    } else {
        start.x.max(tip.x) + AROUND
    };
    let mut line = PathBuilder::stroke(LINK);
    line.move_to(start);
    line.cubic_bezier_to(tip, point(bend, start.y), point(bend, tip.y));
    let foot = tip.x + back * ARROW.as_f32();
    let mut arrow = PathBuilder::stroke(LINK);
    arrow.move_to(point(foot, tip.y - HALF_ARROW));
    arrow.line_to(tip);
    arrow.line_to(point(foot, tip.y + HALF_ARROW));
    for path in [line, arrow] {
        if let Ok(path) = path.build() {
            window.paint_path(path, colours.control);
        }
    }
}
