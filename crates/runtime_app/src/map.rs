//! Boxes and the lines between them. It knows nothing about what they stand for.

use gpui_kit::*;

use ui_appearance::palette;

const LINK: Pixels = px(1.5);
/// From the tip of an arrow to where its line ends.
const TIP: Pixels = px(2.);
const ARROW: Pixels = px(6.);
const HALF_ARROW: Pixels = px(4.);
/// How far a link to the same column goes around.
const AROUND: Pixels = px(26.);

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// From one end to the other, with every bend.
    pub points: Vec<Point<Pixels>>,
    pub colour: Hsla,
    pub width: Pixels,
}

/// Draws the lines over the whole of its parent, whose top left corner they
/// are measured from. `point_at` hears where the pointer is, measured in the same way,
/// or that it is elsewhere.
pub fn lines(
    lines: Vec<Line>,
    point_at: impl Fn(Option<Point<Pixels>>, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            for line in lines {
                let mut points = line.points.into_iter().map(|point| bounds.origin + point);
                let Some(start) = points.next() else {
                    continue;
                };

                let mut path = PathBuilder::stroke(line.width);
                path.move_to(start);
                for point in points {
                    path.line_to(point);
                }

                if let Ok(path) = path.build() {
                    window.paint_path(path, line.colour);
                }
            }

            let seen = window.content_mask().bounds.intersect(&bounds);
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble {
                    let at = event.position - bounds.origin;
                    point_at(seen.contains(&event.position).then_some(at), cx);
                }
            });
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
