//! What follows a finger that moves sideways: pages over one another, and rows that go away.

use std::{
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{
    base::last_horizontal_scroll_claim,
    component::{Icon, StyledExt},
    prelude::FluentBuilder,
    *,
};
use ui_appearance::{palette, text};

use crate::touch::{Act, SLIDE};

/// How far ahead a finger that lets go still counts.
const AHEAD: f32 = 0.15;
const SPEED_OVER: Duration = Duration::from_millis(100);
/// What of its width a page moves while another one slides over it.
const SHIFT_BEHIND: f32 = 0.5;
const DARKEST: f32 = 0.4;
const MOVING_CORNERS: Pixels = px(28.);
/// How far a row goes before letting go sends it away.
const ROW_GOES: Pixels = px(96.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Swipe {
    /// How far the finger is from where it started. To the right is above zero.
    Moved(Pixels),
    LetGo {
        moved: Pixels,
        /// In pixels a second.
        speed: f32,
    },
    Cancelled,
}

impl Swipe {
    /// Whether the finger went on for `least` in this way when it let go, or is fast enough to.
    pub fn goes(self, way: Way, least: Pixels) -> bool {
        let Self::LetGo { moved, speed } = self else {
            return false;
        };
        let end = moved + px(speed * AHEAD);
        match way {
            Way::Left => end <= -least,
            Way::Right => end >= least,
        }
    }
}

#[derive(Default)]
enum Finger {
    /// It is up, or moves something else.
    #[default]
    Elsewhere,
    /// It stopped what was still moving, and has not said where it goes.
    Waits,
    /// Code or a table under it may take it first.
    Offered(Pixels),
    Taken {
        moved: Pixels,
        last: VecDeque<(Instant, Pixels)>,
    },
    /// It let go, and GPUI goes on with its speed.
    Gone,
}

/// Hears a finger that moves sideways over the parent, unless something under it scrolls
/// that way. Put it first in an element that is `relative`. `may` says whether a way leads
/// anywhere.
pub fn swiped(
    id: impl Into<ElementId>,
    may: impl Fn(Way, &App) -> bool + 'static,
    act: impl Fn(Swipe, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let finger = window.use_keyed_state(id, cx, |_, _| Finger::default());
    let act = Rc::new(act);
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                let ScrollDelta::Pixels(delta) = event.delta else {
                    return;
                };
                if phase != DispatchPhase::Capture || event.source != ScrollSource::Touch {
                    return;
                }

                let begins = match event.touch_phase {
                    TouchPhase::Started => hitbox.should_handle_scroll(window),
                    TouchPhase::Moved => matches!(finger.read(cx), Finger::Waits),
                    TouchPhase::Ended | TouchPhase::Cancelled => false,
                };
                if begins {
                    let offered = begin(delta, &may, cx);
                    let is_offered = matches!(offered, Finger::Offered(_));
                    finger.update(cx, |finger, _| *finger = offered);
                    if is_offered {
                        take_unless_scrolled(finger.clone(), act.clone(), window, cx);
                    }

                    return;
                }

                let now = cx.background_executor().now();
                let is_ours = !matches!(
                    finger.read(cx),
                    Finger::Elsewhere | Finger::Waits | Finger::Offered(_)
                );
                let swipe = finger.update(cx, |finger, _| {
                    finger.follow(event.touch_phase, delta.x, now)
                });
                if is_ours && event.touch_phase != TouchPhase::Started {
                    cx.stop_propagation();
                }

                if let Some(swipe) = swipe {
                    act(swipe, window, cx);
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

fn begin(delta: Point<Pixels>, may: &impl Fn(Way, &App) -> bool, cx: &App) -> Finger {
    if delta == Point::default() {
        return Finger::Waits;
    }

    let way = if delta.x > px(0.) {
        Way::Right
    } else {
        Way::Left
    };
    let is_sideways = delta.x.abs() > delta.y.abs();
    if is_sideways && may(way, cx) {
        Finger::Offered(delta.x)
    } else {
        Finger::Elsewhere
    }
}

/// What scrolls sideways under the finger hears the same event later.
fn take_unless_scrolled(
    finger: Entity<Finger>,
    act: Rc<impl Fn(Swipe, &mut Window, &mut App) + 'static>,
    window: &Window,
    cx: &mut App,
) {
    let offered = Instant::now();
    window.defer(cx, move |window, cx| {
        let Finger::Offered(moved) = *finger.read(cx) else {
            return;
        };
        let claim = last_horizontal_scroll_claim();
        if claim.is_some_and(|claim| claim.at() >= offered) {
            finger.update(cx, |finger, _| *finger = Finger::Elsewhere);
            return;
        }

        let now = cx.background_executor().now();
        finger.update(cx, |finger, _| {
            *finger = Finger::Taken {
                moved,
                last: VecDeque::from([(now, moved)]),
            };
        });
        act(Swipe::Moved(moved), window, cx);
    });
}

impl Finger {
    fn follow(&mut self, phase: TouchPhase, by: Pixels, now: Instant) -> Option<Swipe> {
        if phase == TouchPhase::Started {
            *self = Self::Elsewhere;
            return None;
        }

        let Self::Taken { moved, last } = self else {
            if phase != TouchPhase::Moved {
                *self = Self::Elsewhere;
            }

            return None;
        };
        *moved += by;
        let moved = *moved;
        match phase {
            TouchPhase::Started | TouchPhase::Moved => {
                last.push_back((now, moved));
                while last.front().is_some_and(|(at, _)| now - *at > SPEED_OVER) {
                    last.pop_front();
                }

                Some(Swipe::Moved(moved))
            }
            TouchPhase::Ended => {
                let speed = speed(last, now);
                *self = Self::Gone;
                Some(Swipe::LetGo { moved, speed })
            }
            TouchPhase::Cancelled => {
                *self = Self::Elsewhere;
                Some(Swipe::Cancelled)
            }
        }
    }
}

/// A finger that rested before it let go has none.
fn speed(last: &VecDeque<(Instant, Pixels)>, now: Instant) -> f32 {
    let recent = last.iter().find(|(at, _)| now - *at <= SPEED_OVER);
    let (Some((since, from)), Some((_, to))) = (recent, last.back()) else {
        return 0.;
    };
    let seconds = (now - *since).as_secs_f32();
    if seconds > 0. {
        (*to - *from).as_f32() / seconds
    } else {
        0.
    }
}

/// Something on its way from one place to another.
#[derive(Clone, Copy)]
struct Glide {
    from: f32,
    to: f32,
    since: Instant,
}

impl Glide {
    /// `None` once it is there.
    fn at(self, now: Instant) -> Option<f32> {
        let part = (now - self.since).as_secs_f32() / SLIDE.as_secs_f32();
        (part < 1.).then(|| self.from + (self.to - self.from) * ease_out_quint()(part))
    }
}

/// Pages that lie over one another from left to right, such as the list and a chat. One is
/// shown at a time, and another while one of them moves.
pub struct Pages {
    at: usize,
    last: usize,
    moving: Option<Moving>,
}

#[derive(Clone, Copy)]
enum Moving {
    Finger(f32),
    Glide(Glide),
    /// The system shows a picture of the page that leaves, over the page before it.
    Preview,
}

/// The pages to draw, and how far the front one covers the one behind it, from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    pub front: usize,
    pub behind: Option<usize>,
    covers: f32,
}

impl Pages {
    /// `last` is the rightmost page that leads anywhere now.
    pub fn new(at: usize, last: usize) -> Self {
        Self {
            at,
            last,
            moving: None,
        }
    }

    /// The page that is shown, or that is on its way.
    pub fn at(&self) -> usize {
        self.at
    }

    pub fn set_last(&mut self, last: usize) {
        self.last = last;
    }

    /// Whether a finger leads to another page.
    pub fn leads(&self, way: Way) -> bool {
        match way {
            Way::Left => self.at < self.last,
            Way::Right => self.at > 0,
        }
    }

    /// Slides to a page.
    pub fn show(&mut self, page: usize, cx: &App) {
        if page != self.at {
            let from = self.place(cx);
            self.glide(from, page, cx);
        }
    }

    /// Shows a page at once.
    pub fn jump(&mut self, page: usize) {
        self.at = page;
        self.moving = None;
    }

    /// `width` is that of a page.
    pub fn swipe(&mut self, swipe: Swipe, width: Pixels, cx: &App) {
        let at = self.at as f32;
        match swipe {
            Swipe::Moved(moved) => {
                let least = at - f32::from(u8::from(self.leads(Way::Right)));
                let most = at + f32::from(u8::from(self.leads(Way::Left)));
                let place = (at - moved / width).clamp(least, most);
                self.moving = Some(Moving::Finger(place));
            }
            Swipe::LetGo { .. } => {
                let from = self.place(cx);
                let half = width / 2.;
                let page = if from < at && swipe.goes(Way::Right, half) {
                    self.at - 1
                } else if from > at && swipe.goes(Way::Left, half) {
                    self.at + 1
                } else {
                    self.at
                };
                self.glide(from, page, cx);
            }
            Swipe::Cancelled => self.glide(self.place(cx), self.at, cx),
        }
    }

    /// Goes to the page before with Android's back. Call it only if there is one.
    pub fn back(&mut self, phase: BackGesturePhase, cx: &mut App) {
        let is_preview = matches!(self.moving, Some(Moving::Preview));
        match phase {
            BackGesturePhase::Started => {
                let shows = cx.try_global::<BackPicture>().map(|picture| picture.0);
                if shows.is_some_and(|shows| shows()) {
                    self.moving = Some(Moving::Preview);
                }
            }
            BackGesturePhase::Progressed => {}
            BackGesturePhase::Committed if is_preview => self.jump(self.at.saturating_sub(1)),
            BackGesturePhase::Committed => self.show(self.at.saturating_sub(1), cx),
            BackGesturePhase::Cancelled => {
                if is_preview {
                    self.moving = None;
                }
            }
        }
    }

    /// What to draw now. Draws again until nothing moves by itself.
    pub fn shown(&mut self, window: &Window, cx: &App) -> Shown {
        let now = cx.background_executor().now();
        if let Some(Moving::Glide(glide)) = self.moving {
            if glide.at(now).is_some() {
                window.request_animation_frame();
            } else {
                self.moving = None;
            }
        }

        let place = self.place(cx);
        let front = place.ceil();
        let covers = place - front + 1.;
        let has_behind = covers < 1. && front > 0.;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a place is between the first page and the last"
        )]
        let front = front as usize;
        Shown {
            front,
            behind: has_behind.then(|| front - 1),
            covers,
        }
    }

    fn place(&self, cx: &App) -> f32 {
        let at = self.at as f32;
        match self.moving {
            None => at,
            Some(Moving::Finger(place)) => place,
            Some(Moving::Preview) => at - 1.,
            Some(Moving::Glide(glide)) => {
                let now = cx.background_executor().now();
                glide.at(now).unwrap_or(at)
            }
        }
    }

    fn glide(&mut self, from: f32, page: usize, cx: &App) {
        self.at = page;
        let to = page as f32;
        let moves = !cx.reduce_motion() && (from - to).abs() > f32::EPSILON;
        self.moving = moves.then(|| {
            Moving::Glide(Glide {
                from,
                to,
                since: cx.background_executor().now(),
            })
        });
    }
}

/// Lays the page in front over the one behind it. Both fill the parent, which is `relative`.
pub fn pages(shown: Shown, front: AnyElement, behind: Option<AnyElement>, fill: Hsla) -> Div {
    let is_moving = behind.is_some();
    let behind = behind.map(|behind| {
        let shift = match shown.front {
            1 => 0.,
            _ => shown.covers * SHIFT_BEHIND,
        };
        div()
            .absolute()
            .top_0()
            .left(relative(-shift))
            .size_full()
            .child(behind)
    });
    let dark = is_moving.then(|| {
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(hsla(0., 0., 0., DARKEST * shown.covers))
    });
    let front = div()
        .absolute()
        .top_0()
        .left(relative(1. - shown.covers))
        .size_full()
        .bg(fill)
        .when(is_moving, |this| {
            this.rounded(MOVING_CORNERS).shadow_xl().overflow_hidden()
        })
        .child(front);
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .children(behind)
        .children(dark)
        .child(front)
}

struct BackPicture(fn() -> bool);

impl Global for BackPicture {}

/// `shows` is asked when Android's back gesture starts over a page with another behind it. It
/// returns whether the system shows a picture of the page that leaves until the gesture ends,
/// so that the app draws the page behind at once.
pub fn set_back_picture(shows: fn() -> bool, cx: &mut App) {
    cx.set_global(BackPicture(shows));
}

/// What happens to a row that is swiped to the left and let go.
pub struct Sends {
    pub name: SharedString,
    pub icon: Icon,
    pub act: Act,
}

#[derive(Default)]
enum RowPlace {
    #[default]
    Rests,
    Finger(Pixels),
    Glide(Glide),
}

/// A row of a list that goes away to the left with the finger. The same has to be in its menu.
pub fn swiped_row(
    id: impl Into<ElementId>,
    row: impl IntoElement,
    sends: Sends,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let id = id.into();
    let place = window.use_keyed_state((id.clone(), "place"), cx, |_, _| RowPlace::default());
    let now = cx.background_executor().now();
    let moved = match *place.read(cx) {
        RowPlace::Rests => px(0.),
        RowPlace::Finger(moved) => moved,
        RowPlace::Glide(glide) => match glide.at(now) {
            Some(moved) => {
                window.request_animation_frame();
                px(moved)
            }
            None => px(0.),
        },
    };
    let is_moved = moved < px(0.);
    let colours = *palette(cx);
    let (ground, on_ground) = if colours.dark {
        (rgb(0x0023_4a38), rgb(0x00c9_f2d8))
    } else {
        (rgb(0x00cd_eed9), rgb(0x0014_452c))
    };
    let Sends { name, icon, act } = sends;
    let below = is_moved.then(|| {
        div()
            .absolute()
            .inset_0()
            .h_flex()
            .justify_end()
            .gap_2()
            .pr(px(20.))
            .bg(ground)
            .text_color(on_ground)
            .text_size(text(px(15.), cx))
            .font_semibold()
            .child(icon.size(px(20.)).flex_none())
            .child(name)
    });
    let finger = swiped(
        (id, "finger"),
        |way, _| way == Way::Left,
        move |swipe, window, cx| {
            let goes = swipe.goes(Way::Left, ROW_GOES);
            place.update(cx, |place, cx| {
                *place = match (swipe, &*place) {
                    (Swipe::Moved(moved), _) => RowPlace::Finger(moved.min(px(0.))),
                    (_, RowPlace::Finger(from)) if !goes && !cx.reduce_motion() => {
                        RowPlace::Glide(Glide {
                            from: from.as_f32(),
                            to: 0.,
                            since: cx.background_executor().now(),
                        })
                    }
                    _ => RowPlace::Rests,
                };
                cx.notify();
            });

            if goes {
                act(window, cx);
            }
        },
        window,
        cx,
    );
    div()
        .relative()
        .overflow_hidden()
        .child(finger)
        .children(below)
        .child(
            div()
                .relative()
                .left(moved)
                .when(is_moved, |this| {
                    this.bg(colours.raised).rounded_r(px(14.)).overflow_hidden()
                })
                .child(row),
        )
}

/// Hears a finger that rests on the parent, such as to open a menu. Put it first in an element
/// that is `relative`. Everything in the menu also has to be somewhere with a button.
pub fn held(act: impl Fn(&mut Window, &mut App) + 'static) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            window.on_mouse_event(move |held: &LongPressEvent, phase, window, cx| {
                let begins = phase == DispatchPhase::Bubble
                    && held.phase == TouchPhase::Started
                    && hitbox.is_hovered(window);
                if begins {
                    window.prevent_default();
                    cx.stop_propagation();
                    act(window, cx);
                }
            });
        },
    )
    .absolute()
    .inset_0()
}
