//! What the agents did on a day, played back on the map.

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui_kit::{
    component::{StyledExt, TitleBar},
    *,
};
use runtime_protocol::id::{RouteId, Timestamp};
use swarm_protocol::{
    history::{Outcome, What},
    id::AgentId,
    time::{DAY, HOUR, MINUTE, day},
};
use ui_appearance::{
    focus_line_inside, icon_button, list_entry, palette, pick, quiet_button, select, text,
};

use crate::{
    icons,
    map::map,
    moment::{By, Happened, Happening, activity, agents_at, happenings, said_at},
    panel::close_button,
    parts::{HEADER, picture_of},
    shown::{Page, Shown},
    swarm::Swarm,
    words::{all_of, clock, day_name},
};

const TICK: Duration = Duration::from_millis(100);
const SPEEDS: [u32; 4] = [10, 60, 300, 1200];
/// For as long as the history of rounds is kept.
const DAYS: u64 = 30;
const GRAPH: Pixels = px(44.);
const TALLEST: f32 = 40.;
const DOT: Pixels = px(12.);

pub struct HistoryPage {
    swarm: Entity<Swarm>,
    shown: Entity<Shown>,
    /// The start of the day that shows, in UTC.
    start: Timestamp,
    /// `None` is now.
    moment: Option<Timestamp>,
    speed: u32,
    /// Counts up whenever playing starts or stops.
    plays: u64,
    is_playing: bool,
    graph: Rc<Cell<Bounds<Pixels>>>,
}

impl HistoryPage {
    pub fn new(swarm: Entity<Swarm>, shown: Entity<Shown>, cx: &mut Context<Self>) -> Self {
        cx.observe(&swarm, |_, _, cx| cx.notify()).detach();
        cx.observe(&shown, |_, _, cx| cx.notify()).detach();
        let now = swarm.read(cx).now();
        Self {
            swarm,
            shown,
            start: Timestamp(day(now) * DAY),
            moment: None,
            speed: 60,
            plays: 0,
            is_playing: false,
            graph: Rc::default(),
        }
    }

    fn now(&self, cx: &App) -> Timestamp {
        self.swarm.read(cx).now()
    }

    fn at(&self, cx: &App) -> Timestamp {
        self.moment.unwrap_or_else(|| self.now(cx))
    }

    /// The last moment of the day that there is something to see of.
    fn last(&self, cx: &App) -> Timestamp {
        self.now(cx).min(Timestamp(self.start.0 + DAY - 1))
    }

    fn set_moment(&mut self, moment: u64, cx: &mut Context<Self>) {
        let last = self.last(cx).0;
        self.moment = Some(Timestamp(moment.clamp(self.start.0.min(last), last)));
        cx.notify();
    }

    fn back_to_now(&mut self, cx: &mut Context<Self>) {
        self.pause(cx);
        self.moment = None;
        self.start = Timestamp(day(self.now(cx)) * DAY);
        cx.notify();
    }

    fn show_day(&mut self, start: Timestamp, cx: &mut Context<Self>) {
        self.pause(cx);
        self.start = start;
        let is_today = day(self.now(cx)) == day(start);
        self.moment = (!is_today).then(|| Timestamp(start.0 + 12 * HOUR));
        cx.notify();
    }

    fn pause(&mut self, cx: &mut Context<Self>) {
        self.plays += 1;
        self.is_playing = false;
        cx.notify();
    }

    /// Goes on from the moment that shows, or from the start of the day if there
    /// is nothing after it.
    fn play(&mut self, cx: &mut Context<Self>) {
        self.plays += 1;
        self.is_playing = true;
        let is_at_end = self.moment.is_none_or(|moment| moment >= self.last(cx));
        if is_at_end {
            self.moment = Some(self.start);
        }

        let play = self.plays;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let goes_on = this.update(cx, |this, cx| this.step(play, cx));
                if !goes_on.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn step(&mut self, play: u64, cx: &mut Context<Self>) -> bool {
        if self.plays != play {
            return false;
        }

        let step = u64::from(self.speed) * TICK.as_millis() as u64;
        let next = self.at(cx).0 + step;
        self.set_moment(next, cx);
        let goes_on = next < self.last(cx).0;
        if !goes_on {
            self.pause(cx);
        }

        goes_on
    }

    fn point_at(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let graph = self.graph.get();
        let width = graph.size.width.as_f32().max(1.);
        let share = ((position.x - graph.origin.x).as_f32() / width).clamp(0., 1.);
        self.pause(cx);
        self.set_moment(self.start.0 + (f64::from(share) * DAY as f64) as u64, cx);
    }

    fn press(&mut self, key: &str, cx: &mut Context<Self>) {
        let at = self.at(cx).0;
        let moment = match key {
            "left" | "down" => at.saturating_sub(MINUTE),
            "right" | "up" => at + MINUTE,
            "pageup" => at + HOUR,
            "pagedown" => at.saturating_sub(HOUR),
            "home" => self.start.0,
            "end" => self.start.0 + DAY,
            _ => return,
        };
        self.pause(cx);
        self.set_moment(moment, cx);
        cx.stop_propagation();
    }

    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let now = self.now(cx);
        let (picture, name) = if self.is_playing {
            (icons::PAUSE, "Pause")
        } else {
            (icons::PLAY, "Play")
        };
        let today = day(now);
        let days = (0..DAYS)
            .map(|back| {
                let start = Timestamp(today.saturating_sub(back) * DAY);
                (day_name(start, now).into(), start, start == self.start)
            })
            .collect();
        let speeds = SPEEDS
            .iter()
            .map(|speed| (format!("{speed}×").into(), *speed, *speed == self.speed))
            .collect();
        let (of_day, of_speed) = (cx.entity(), cx.entity());
        div()
            .h_flex()
            .flex_wrap()
            .gap(px(10.))
            .child(icon_button("play", picture, name, cx).on_click(cx.listener(
                |this, _, _, cx| {
                    if this.is_playing {
                        this.pause(cx);
                    } else {
                        this.play(cx);
                    }
                },
            )))
            .child(pick(
                select("day", "Day", None, day_name(self.start, now), cx).w(px(140.)),
                days,
                move |start, _, cx| of_day.update(cx, |this, cx| this.show_day(start, cx)),
            ))
            .child(
                div()
                    .font_semibold()
                    .child(format!("{} UTC", clock(self.at(cx)))),
            )
            .child(div().flex_1())
            .child(pick(
                select("speed", "Speed", None, format!("{}×", self.speed), cx).w(px(90.)),
                speeds,
                move |speed, _, cx| {
                    of_speed.update(cx, |this, cx| {
                        this.speed = speed;
                        cx.notify();
                    });
                },
            ))
            .child(
                quiet_button("back-to-now", "Back to now", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.back_to_now(cx))),
            )
    }

    fn graph(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let filter = self.shown.read(cx).filter;
        let parts = activity(self.swarm.read(cx).book(), self.start, filter);
        let most = parts.iter().copied().max().unwrap_or_default().max(1);
        let at = self.at(cx);
        let share = (at.0.saturating_sub(self.start.0) as f32 / DAY as f32).clamp(0., 1.);
        let bars = parts.iter().enumerate().map(|(index, count)| {
            let is_before = (index as f32 / parts.len() as f32) < share;
            let height = if *count == 0 {
                0.
            } else {
                (*count as f32 / most as f32 * TALLEST).max(4.)
            };
            div()
                .flex_1()
                .h(px(height))
                .rounded(px(2.))
                .bg(if is_before {
                    colours.accent
                } else {
                    colours.control
                })
        });
        let place = self.graph.clone();
        let time = format!("{} UTC", clock(at));
        let graph = div()
            .id("time")
            .test_support()
            .role(Role::Slider)
            .aria_label("Time")
            .aria_value(time)
            .aria_numeric_value(f64::from(share) * 1440.)
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(1440.)
            .focusable()
            .tab_index(0)
            .relative()
            .w_full()
            .h(GRAPH)
            .cursor_pointer()
            .rounded(px(4.))
            .child(
                canvas(move |bounds, _, _| place.set(bounds), |_, (), _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .size_full()
                    .flex()
                    .items_end()
                    .gap(px(2.))
                    .children(bars),
            )
            .child(
                div()
                    .absolute()
                    .left(relative(share))
                    .top(px(-2.))
                    .bottom(px(-2.))
                    .w(px(2.))
                    .bg(colours.text)
                    .child(
                        div()
                            .absolute()
                            .top(px(-4.))
                            .left(px(-5.))
                            .size(DOT)
                            .rounded_full()
                            .bg(colours.text),
                    ),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.point_at(event.position, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.point_at(event.position, cx);
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.press(&event.keystroke.key, cx);
            }));
        focus_line_inside(graph, cx)
    }

    /// The map at the moment that shows, above the controls. `room` is how wide
    /// the page is.
    pub fn page(&self, room: Pixels, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let swarm = self.swarm.read(cx);
        let filter = self.shown.read(cx).filter;
        let at = self.at(cx);
        let nodes = agents_at(swarm.book(), at, filter);
        let nodes = nodes.into_iter().map(Into::into).collect();
        let said = said_at(swarm.book(), at, filter);
        let picker = self.shown.clone();
        let pick = Rc::new(move |agent, cx: &mut App| {
            picker.update(cx, |shown, cx| {
                shown.go(Page::Agent(agent), cx);
            });
        });
        let map = map(nodes, said, None, pick, (swarm, &self.shown), room, cx);
        let hours = (0..=6).map(|part| format!("{:02}:00", part * 4));
        div()
            .v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().child(map))
            .child(
                div()
                    .v_flex()
                    .flex_none()
                    .gap(px(10.))
                    .px_6()
                    .pt_3()
                    .pb(px(14.))
                    .bg(colours.side)
                    .child(self.controls(cx))
                    .child(self.graph(cx))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_size(text(px(12.), cx))
                            .text_color(colours.muted)
                            .children(hours),
                    ),
            )
    }

    /// Everything that happened on the day, beside the map.
    pub fn panel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let swarm = self.swarm.read(cx);
        let filter = self.shown.read(cx).filter;
        let happened = happenings(swarm.book(), self.start, filter);
        let current = self
            .moment
            .and_then(|moment| happened.iter().position(|happening| happening.at <= moment));
        let rows: Vec<_> = happened
            .iter()
            .enumerate()
            .map(|(index, happening)| {
                let words = says(happening, swarm, cx);
                let time = clock(happening.at);
                let picture = happening.agent.map_or_else(
                    || {
                        div()
                            .flex_none()
                            .size(px(22.))
                            .rounded_full()
                            .bg(colours.selected)
                    },
                    |agent| picture_of(agent, px(22.), swarm, cx),
                );
                let name = happening.agent.and_then(|agent| swarm.book().name(agent));
                let is_by_chat = matches!(happening.what, Happened::Said { by: By::Chat, .. });
                let nobody = if is_by_chat { "A chat" } else { "You" };
                let label = format!("{}, {time} UTC: {words}", name.unwrap_or(nobody));
                let at = happening.at;
                list_entry(
                    format!("happening-{index}"),
                    label,
                    current == Some(index),
                    cx,
                )
                .rounded_none()
                .items_start()
                .gap(px(10.))
                .px_4()
                .py_2()
                .text_size(text(px(13.), cx))
                .child(picture)
                .child(div().flex_1().min_w_0().child(words))
                .child(
                    div()
                        .flex_none()
                        .text_size(text(px(12.5), cx))
                        .text_color(colours.muted)
                        .child(time),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.pause(cx);
                    this.set_moment(at.0, cx);
                }))
            })
            .collect();
        let is_empty = rows.is_empty();
        div()
            .v_flex()
            .size_full()
            .child(
                TitleBar::new()
                    .h(HEADER)
                    .pl_4()
                    .pr(px(10.))
                    .border_b_0()
                    .bg(colours.side)
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(text(px(15.), cx))
                                    .font_semibold()
                                    .child("What happened"),
                            )
                            .child(close_button(&self.shown, cx)),
                    ),
            )
            .child(
                div()
                    .id("happenings")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows)
                    .children(is_empty.then(|| {
                        div()
                            .px_4()
                            .text_color(colours.muted)
                            .child("Nothing happened on this day")
                    })),
            )
    }
}

fn says(happening: &Happening, swarm: &Swarm, cx: &App) -> String {
    let name = |agent: &AgentId| {
        let name = swarm.book().name(*agent);
        name.unwrap_or("a deleted agent").to_owned()
    };
    let by = |words: &str, by: &By| match by {
        By::Agent(agent) => format!("{words} by {}", name(agent)),
        By::Chat => format!("{words} by a chat"),
        By::Person => format!("{words} by you"),
    };
    let route = |route: &Option<RouteId>| match route {
        Some(route) => swarm.route_name(Some(*route), cx),
        None => "the group’s route".to_owned(),
    };
    match &happening.what {
        Happened::Started { by: starter } => by("Started", starter),
        Happened::Round {
            outcome: Outcome::Failed,
            ..
        } => "Round failed".to_owned(),
        Happened::Round {
            outcome: Outcome::Stopped,
            ..
        } => "Round stopped".to_owned(),
        Happened::Round { summary, .. } => summary.clone(),
        Happened::Changed { by: actor, what } => match what {
            What::Paused => by("Paused", actor),
            What::Resumed => by("Resumed", actor),
            What::Stopped => by("Stopped", actor),
            What::Archived => by("Archived", actor),
            What::Restored => by("Restored", actor),
            What::DutyChanged => by("Duty changed", actor),
            What::RouteChanged { from, to } => {
                format!("Moved from {} to {}", route(from), route(to))
            }
        },
        Happened::Said { by, to, text, .. } => {
            let to: Vec<String> = to.iter().map(name).collect();
            let verb = match by {
                By::Agent(_) => "Told",
                By::Chat => "A chat told",
                By::Person => "You told",
            };
            format!("{verb} {}: “{text}”", all_of(&to))
        }
        Happened::Deleted => "Deleted".to_owned(),
    }
}
