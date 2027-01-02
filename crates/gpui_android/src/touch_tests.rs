use gpui::{Pixels, Point, TouchEvent, TouchPhase, point, px};

use crate::touch::TouchTracker;

fn at(y: f32) -> Point<Pixels> {
    point(px(100.), px(y))
}

fn seen(events: &[TouchEvent]) -> Vec<(u64, TouchPhase, Point<Pixels>)> {
    events
        .iter()
        .map(|event| (event.id.0, event.phase, event.position))
        .collect()
}

#[test]
fn bundled_positions_come_once_each_in_order_before_the_newest() {
    let mut touches = TouchTracker::default();
    let mut events = vec![touches.started(0, at(10.))];
    events.extend(touches.moved(0, [at(20.), at(30.)].into_iter(), at(40.)));
    events.extend(touches.moved(0, [at(50.)].into_iter(), at(60.)));
    events.extend(touches.ended(0, at(60.)));

    assert_eq!(
        seen(&events),
        [
            (0, TouchPhase::Started, at(10.)),
            (0, TouchPhase::Moved, at(20.)),
            (0, TouchPhase::Moved, at(30.)),
            (0, TouchPhase::Moved, at(40.)),
            (0, TouchPhase::Moved, at(50.)),
            (0, TouchPhase::Moved, at(60.)),
            (0, TouchPhase::Ended, at(60.)),
        ]
    );
}

#[test]
fn two_fingers_keep_their_own_positions() {
    let mut touches = TouchTracker::default();
    touches.started(0, at(10.));
    touches.started(1, at(500.));
    let mut events = touches.moved(0, [at(20.)].into_iter(), at(30.));
    events.extend(touches.moved(1, [at(490.)].into_iter(), at(480.)));
    events.extend(touches.ended(0, at(30.)));
    events.extend(touches.moved(1, [at(470.)].into_iter(), at(460.)));

    assert_eq!(
        seen(&events),
        [
            (0, TouchPhase::Moved, at(20.)),
            (0, TouchPhase::Moved, at(30.)),
            (1, TouchPhase::Moved, at(490.)),
            (1, TouchPhase::Moved, at(480.)),
            (0, TouchPhase::Ended, at(30.)),
            (1, TouchPhase::Moved, at(470.)),
            (1, TouchPhase::Moved, at(460.)),
        ]
    );
}

#[test]
fn a_tap_has_no_movement() {
    let mut touches = TouchTracker::default();
    let mut events = vec![touches.started(0, at(10.))];
    events.extend(touches.ended(0, at(10.)));

    assert_eq!(
        seen(&events),
        [
            (0, TouchPhase::Started, at(10.)),
            (0, TouchPhase::Ended, at(10.)),
        ]
    );
}

#[test]
fn a_finger_that_never_started_reports_nothing() {
    let mut touches = TouchTracker::default();

    assert!(touches.moved(3, [at(20.)].into_iter(), at(30.)).is_empty());
    assert!(touches.ended(3, at(30.)).is_empty());
}
