//! `MotionEvent` to GPUI's raw touch events.
//!
//! GPUI recognizes taps, pans, flings and long presses from `TouchEvent`s itself, so the
//! platform only reports which finger went where. Android hands each finger a pointer id that
//! it reuses for later touches, while GPUI wants an id that is never reused; the tracker maps
//! one to the other.

use std::collections::HashMap;

use android_activity::input::{MotionAction, MotionEvent};
use gpui::{Pixels, Point, TouchEvent, TouchId, TouchPhase, px};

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
    pub(crate) fn translate(&mut self, event: &MotionEvent<'_>, scale: f32) -> Vec<TouchEvent> {
        let position =
            |x: f32, y: f32| -> Point<Pixels> { Point::new(px(x / scale), px(y / scale)) };
        let mut events = Vec::new();
        match event.action() {
            MotionAction::Down | MotionAction::PointerDown => {
                let pointer = event.pointer_at_index(event.pointer_index());
                let id = TouchId(self.next_id);
                self.next_id += 1;
                let at = position(pointer.x(), pointer.y());
                self.active.insert(pointer.pointer_id(), (id, at));
                events.push(touch(id, TouchPhase::Started, at));
            }
            MotionAction::Move => {
                for pointer in event.pointers() {
                    if let Some((id, last)) = self.active.get_mut(&pointer.pointer_id()) {
                        *last = position(pointer.x(), pointer.y());
                        events.push(touch(*id, TouchPhase::Moved, *last));
                    }
                }
            }
            MotionAction::Up | MotionAction::PointerUp => {
                let pointer = event.pointer_at_index(event.pointer_index());
                if let Some((id, last)) = self.active.remove(&pointer.pointer_id()) {
                    let at = position(pointer.x(), pointer.y());
                    if at != last {
                        events.push(touch(id, TouchPhase::Moved, at));
                    }

                    events.push(touch(id, TouchPhase::Ended, at));
                }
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

    /// A touch that does nothing. GPUI shows no hover after one, as it would at the place of a
    /// back gesture if the window was never touched.
    pub(crate) fn empty(&mut self, position: Point<Pixels>) -> TouchEvent {
        let id = TouchId(self.next_id);
        self.next_id += 1;
        touch(id, TouchPhase::Cancelled, position)
    }

    /// Cancels every touch in flight, when the window goes away mid-gesture.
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
