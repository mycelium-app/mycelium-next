//! `MotionEvent` to GPUI's raw touch events.
//!
//! GPUI recognizes taps, pans, flings and long presses from `TouchEvent`s itself, so the
//! platform only reports which finger went where. Android hands each finger a pointer id that
//! it reuses for later touches, while GPUI wants an id that is never reused; the tracker maps
//! one to the other.

use std::collections::HashMap;

#[cfg(target_os = "android")]
use android_activity::input::{Axis, MotionAction, MotionEvent};
#[cfg(target_os = "android")]
use gpui::px;
use gpui::{Pixels, Point, TouchEvent, TouchId, TouchPhase};

#[derive(Default)]
pub(crate) struct TouchTracker {
    /// Where each finger was last reported.
    active: HashMap<i32, (TouchId, Point<Pixels>)>,
    next_id: u64,
}

impl TouchTracker {
    /// Translates one motion event into zero or more touch events. `scale` is the number of
    /// physical pixels per logical pixel. A quick swipe may reach the app without a movement,
    /// and GPUI takes a touch without one for a tap where it ended.
    #[cfg(target_os = "android")]
    pub(crate) fn translate(&mut self, event: &MotionEvent<'_>, scale: f32) -> Vec<TouchEvent> {
        let position =
            |x: f32, y: f32| -> Point<Pixels> { Point::new(px(x / scale), px(y / scale)) };
        let mut events = Vec::new();
        match event.action() {
            MotionAction::Down | MotionAction::PointerDown => {
                let pointer = event.pointer_at_index(event.pointer_index());
                let at = position(pointer.x(), pointer.y());
                events.push(self.started(pointer.pointer_id(), at));
            }
            MotionAction::Move => {
                for pointer in event.pointers() {
                    let bundled = pointer
                        .history()
                        .map(|past| position(past.axis_value(Axis::X), past.axis_value(Axis::Y)));
                    let newest = position(pointer.x(), pointer.y());
                    events.extend(self.moved(pointer.pointer_id(), bundled, newest));
                }
            }
            MotionAction::Up | MotionAction::PointerUp => {
                let pointer = event.pointer_at_index(event.pointer_index());
                let at = position(pointer.x(), pointer.y());
                events.extend(self.ended(pointer.pointer_id(), at));
            }
            MotionAction::Cancel => {
                for pointer in event.pointers() {
                    if let Some((id, _)) = self.active.remove(&pointer.pointer_id()) {
                        events.push(touch(
                            id,
                            TouchPhase::Cancelled,
                            position(pointer.x(), pointer.y()),
                        ));
                    }
                }
                self.active.clear();
            }
            // Hover, wheel and button actions come from mice and styluses, which the glue's
            // default filter (touchscreen sources only) does not deliver anyway.
            _ => {}
        }
        events
    }

    pub(crate) fn started(&mut self, pointer: i32, at: Point<Pixels>) -> TouchEvent {
        let id = TouchId(self.next_id);
        self.next_id += 1;
        self.active.insert(pointer, (id, at));
        touch(id, TouchPhase::Started, at)
    }

    /// Reports each position that Android bundled into one event, in order, then the newest.
    pub(crate) fn moved(
        &mut self,
        pointer: i32,
        bundled: impl Iterator<Item = Point<Pixels>>,
        newest: Point<Pixels>,
    ) -> Vec<TouchEvent> {
        let Some((id, last)) = self.active.get_mut(&pointer) else {
            return Vec::new();
        };
        *last = newest;
        bundled
            .chain([newest])
            .map(|at| touch(*id, TouchPhase::Moved, at))
            .collect()
    }

    pub(crate) fn ended(&mut self, pointer: i32, at: Point<Pixels>) -> Vec<TouchEvent> {
        let Some((id, last)) = self.active.remove(&pointer) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        if at != last {
            events.push(touch(id, TouchPhase::Moved, at));
        }

        events.push(touch(id, TouchPhase::Ended, at));
        events
    }

    /// A touch that does nothing. GPUI shows no hover after one, as it would at the place of a
    /// back gesture if the window was never touched.
    #[cfg(target_os = "android")]
    pub(crate) fn empty(&mut self, position: Point<Pixels>) -> TouchEvent {
        let id = TouchId(self.next_id);
        self.next_id += 1;
        touch(id, TouchPhase::Cancelled, position)
    }

    /// Cancels every touch in flight, when the window goes away mid-gesture.
    #[cfg(target_os = "android")]
    pub(crate) fn cancel_all(&mut self, last_position: Point<Pixels>) -> Vec<TouchEvent> {
        self.active
            .drain()
            .map(|(_, (id, _))| touch(id, TouchPhase::Cancelled, last_position))
            .collect()
    }
}

fn touch(id: TouchId, phase: TouchPhase, position: Point<Pixels>) -> TouchEvent {
    TouchEvent {
        id,
        phase,
        position,
        predicted_position: None,
        force: None,
    }
}
