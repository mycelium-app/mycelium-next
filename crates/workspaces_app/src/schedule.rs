//! When an assistant gets a message on its own, in words, and the form for it.

use gpui_kit::{
    component::{
        StyledExt,
        input::{InputState, TextareaState},
        switch::Switch,
    },
    *,
};
use jiff::{Timestamp as Moment, civil::Date, tz::TimeZone};
use runtime_protocol::id::{GroupId, Timestamp};
use ui_appearance::{confirm, field, palette, problem};
use workspaces_protocol::{
    message::What,
    record::{AssistantId, Repeats, Schedule, ScheduleId},
};

use crate::{
    controls::{TextBox, delete_button, main_button, quiet_button, select, text, text_field},
    menu::pick,
    servers::Servers,
};

const DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// Such as "Weekdays at 09:00 UTC".
pub fn describe(schedule: &Schedule) -> String {
    let time = shown_time(schedule.minute);
    let repeats = match schedule.repeats {
        Repeats::Hourly => match schedule.minute % 60 {
            0 => "Every hour".to_owned(),
            1 => "Every hour, 1 minute past".to_owned(),
            minute => format!("Every hour, {minute} minutes past"),
        },
        Repeats::Daily => format!("Every day at {time} UTC"),
        Repeats::Weekdays => format!("Weekdays at {time} UTC"),
        Repeats::Weekly(day) => format!("Every {} at {time} UTC", day_name(day)),
        Repeats::Monthly(1) => format!("First day of each month at {time} UTC"),
        Repeats::Monthly(day) => format!("Day {day} of each month at {time} UTC"),
        Repeats::Once(day) => {
            let day = date(day).map(|day| day.strftime("%-d %B %Y").to_string());
            format!("{} at {time} UTC", day.unwrap_or_default())
        }
    };
    if schedule.is_paused {
        return format!("{repeats}, paused");
    }

    repeats
}

fn day_name(day: u8) -> &'static str {
    DAYS.get(usize::from(day)).copied().unwrap_or("Sunday")
}

fn shown_time(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

fn date(midnight: u64) -> Option<Date> {
    let at = Moment::from_millisecond(midnight.try_into().ok()?).ok()?;
    Some(at.to_zoned_datetime(TimeZone::UTC).date())
}

/// Minutes since midnight.
fn read_time(text: &str) -> Result<u16, &'static str> {
    const WRONG: &str = "Enter a time such as 09:00";
    let (hours, minutes) = text.trim().split_once(':').ok_or(WRONG)?;
    let hours: u16 = hours.parse().map_err(|_| WRONG)?;
    let minutes: u16 = minutes.parse().map_err(|_| WRONG)?;
    if hours > 23 || minutes > 59 {
        return Err(WRONG);
    }

    Ok(hours * 60 + minutes)
}

fn read_minute(text: &str) -> Result<u16, &'static str> {
    let minute = text.trim().parse::<u16>().ok();
    let minute = minute.filter(|minute| *minute < 60);
    minute.ok_or("Enter a minute from 0 to 59")
}

/// The milliseconds of its midnight in UTC.
fn read_date(text: &str) -> Result<u64, &'static str> {
    const WRONG: &str = "Enter a date such as 2027-01-31";
    let date: Date = text.trim().parse().map_err(|_| WRONG)?;
    let midnight = date.to_zoned_datetime(TimeZone::UTC).map_err(|_| WRONG)?;
    let midnight = midnight.timestamp().as_millisecond();
    midnight.try_into().map_err(|_| WRONG)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Every {
    Hour,
    Day,
    Weekday,
    Week,
    Month,
    Once,
}

impl Every {
    const ALL: [(&str, Self); 6] = [
        ("Every hour", Self::Hour),
        ("Every day", Self::Day),
        ("Weekdays", Self::Weekday),
        ("Every week", Self::Week),
        ("Every month", Self::Month),
        ("Once", Self::Once),
    ];

    fn of(repeats: Repeats) -> Self {
        match repeats {
            Repeats::Hourly => Self::Hour,
            Repeats::Daily => Self::Day,
            Repeats::Weekdays => Self::Weekday,
            Repeats::Weekly(_) => Self::Week,
            Repeats::Monthly(_) => Self::Month,
            Repeats::Once(_) => Self::Once,
        }
    }

    fn name(self) -> &'static str {
        let mut all = Self::ALL.iter();
        all.find(|(_, every)| *every == self)
            .map_or("", |(name, _)| name)
    }
}

/// The person is done with the form.
pub struct Done;

pub struct ScheduleForm {
    servers: Entity<Servers>,
    group: Option<GroupId>,
    assistant: AssistantId,
    /// `None` for a new one.
    schedule: Option<ScheduleId>,
    is_paused: bool,
    name: Entity<InputState>,
    message: Entity<TextareaState>,
    every: Every,
    week_day: u8,
    month_day: u8,
    time: Entity<InputState>,
    minute: Entity<InputState>,
    date: Entity<InputState>,
    problems: Problems,
}

#[derive(Default)]
struct Problems {
    name: Option<SharedString>,
    message: Option<SharedString>,
    time: Option<SharedString>,
    date: Option<SharedString>,
}

impl EventEmitter<Done> for ScheduleForm {}

impl ScheduleForm {
    pub fn new(
        servers: Entity<Servers>,
        group: Option<GroupId>,
        assistant: AssistantId,
        schedule: Option<(ScheduleId, &Schedule)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let known = schedule.map(|(_, schedule)| schedule.clone());
        let repeats = known.as_ref().map(|known| known.repeats);
        let is_paused = known.as_ref().is_some_and(|known| known.is_paused);
        let minute = known.as_ref().map_or(9 * 60, |known| known.minute);
        let day = match repeats {
            Some(Repeats::Once(day)) => date(day).map(|day| day.to_string()),
            _ => None,
        };
        let mut input = |value: String, hint: &'static str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(value)
            })
        };
        let name = known.as_ref().map(|known| known.name.clone());
        let name = input(name.unwrap_or_default(), "");
        let time = input(shown_time(minute), "09:00");
        let past = input((minute % 60).to_string(), "0");
        let date = input(day.unwrap_or_default(), "2027-01-31");
        let text = known.map(|known| known.message).unwrap_or_default();
        let message = cx.new(|cx| TextareaState::new(window, cx).default_value(text));
        name.update(cx, |name, cx| name.focus(window, cx));
        Self {
            servers,
            group,
            assistant,
            schedule: schedule.map(|(id, _)| id),
            is_paused,
            name,
            message,
            every: repeats.map_or(Every::Weekday, Every::of),
            week_day: match repeats {
                Some(Repeats::Weekly(day)) => day,
                _ => 0,
            },
            month_day: match repeats {
                Some(Repeats::Monthly(day)) => day,
                _ => 1,
            },
            time,
            minute: past,
            date,
            problems: Problems::default(),
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        let message = self.message.read(cx).value().trim().to_owned();
        let minute = match self.every {
            Every::Hour => read_minute(&self.minute.read(cx).value()),
            _ => read_time(&self.time.read(cx).value()),
        };
        let now = crate::servers::now();
        let day = match self.every {
            Every::Once => read_date(&self.date.read(cx).value()).and_then(|day| {
                let at = day + u64::from(minute.unwrap_or_default()) * 60_000;
                if at > now.0 {
                    Ok(day)
                } else {
                    Err("The date and time must be in the future")
                }
            }),
            _ => Ok(0),
        };
        self.problems = Problems {
            name: name.is_empty().then(|| "Enter a name".into()),
            message: message
                .is_empty()
                .then(|| "Enter the message to send".into()),
            time: minute.err().map(SharedString::from),
            date: day.err().map(SharedString::from),
        };
        cx.notify();
        if self.problems.name.is_some() {
            return self.name.update(cx, |input, cx| input.focus(window, cx));
        }

        if self.problems.message.is_some() {
            return self.message.update(cx, |input, cx| input.focus(window, cx));
        }

        let (Ok(minute), Ok(day)) = (minute, day) else {
            let wrong = match (minute, self.every) {
                (Ok(_), _) => &self.date,
                (Err(_), Every::Hour) => &self.minute,
                (Err(_), _) => &self.time,
            };
            return wrong.update(cx, |input, cx| input.focus(window, cx));
        };
        let repeats = match self.every {
            Every::Hour => Repeats::Hourly,
            Every::Day => Repeats::Daily,
            Every::Weekday => Repeats::Weekdays,
            Every::Week => Repeats::Weekly(self.week_day),
            Every::Month => Repeats::Monthly(self.month_day),
            Every::Once => Repeats::Once(day),
        };
        let what = What::SaveSchedule {
            assistant: self.assistant,
            schedule: self.schedule.unwrap_or_else(ScheduleId::generate),
            to: Schedule {
                name,
                message,
                repeats,
                minute,
                since: Timestamp(now.0),
                is_paused: self.is_paused,
            },
        };
        let group = self.group;
        self.servers
            .update(cx, |servers, cx| servers.change(group, what, cx));
        cx.emit(Done);
    }

    fn delete(&self, schedule: ScheduleId, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value();
        let this = cx.entity();
        confirm(
            format!("Delete “{name}”?"),
            "The assistant no longer gets this message. This cannot be undone.",
            "Delete",
            window,
            cx,
            move |_, cx| {
                this.update(cx, |this, cx| {
                    let what = What::DeleteSchedule {
                        assistant: this.assistant,
                        schedule,
                    };
                    let group = this.group;
                    this.servers
                        .update(cx, |servers, cx| servers.change(group, what, cx));
                    cx.emit(Done);
                });
            },
        );
    }

    fn repeats(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity();
        let chosen = self.every;
        let options: Vec<(SharedString, Every, bool)> = Every::ALL
            .iter()
            .map(|(name, every)| ((*name).into(), *every, *every == chosen))
            .collect();
        let button = select("repeats", "Repeats", None, self.every.name(), cx);
        pick("Repeats", button, options, move |every, _, cx| {
            this.update(cx, |this, cx| {
                this.every = every;
                cx.notify();
            });
        })
    }

    fn pause(&self, cx: &mut Context<Self>) -> Div {
        let paused = Switch::new("paused")
            .checked(self.is_paused)
            .accessibility_label("Paused")
            .on_click(cx.listener(|this, is_paused: &bool, _, cx| {
                this.is_paused = *is_paused;
                cx.notify();
            }));
        div()
            .h_flex()
            .justify_between()
            .text_size(text(px(13.), cx))
            .text_color(palette(cx).muted)
            .child("Paused")
            .child(paused)
    }

    /// Which day it is, for what does not repeat each day.
    fn day(&self, cx: &mut Context<Self>) -> Option<Div> {
        let this = cx.entity();
        match self.every {
            Every::Hour | Every::Day | Every::Weekday => None,
            Every::Week => {
                let chosen = self.week_day;
                let options: Vec<(SharedString, u8, bool)> = DAYS
                    .iter()
                    .zip(0..)
                    .map(|(name, day)| ((*name).into(), day, day == chosen))
                    .collect();
                let button = select("week-day", "Day", None, day_name(self.week_day), cx);
                let days = pick("Day", button, options, move |day, _, cx| {
                    this.update(cx, |this, cx| {
                        this.week_day = day;
                        cx.notify();
                    });
                });
                Some(field("Day", days, cx))
            }
            Every::Month => {
                let chosen = self.month_day;
                let options: Vec<(SharedString, u8, bool)> = (1..=31)
                    .map(|day| (day.to_string().into(), day, day == chosen))
                    .collect();
                let button = select("month-day", "Day", None, self.month_day.to_string(), cx);
                let days = pick("Day", button, options, move |day, _, cx| {
                    this.update(cx, |this, cx| {
                        this.month_day = day;
                        cx.notify();
                    });
                });
                Some(field("Day", days, cx))
            }
            Every::Once => {
                let problem = self.problems.date.as_ref();
                Some(text_field("Date (UTC)", &self.date, problem, cx))
            }
        }
    }
}

impl Render for ScheduleForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (label, time) = match self.every {
            Every::Hour => ("Minutes past", &self.minute),
            _ => ("Time (UTC)", &self.time),
        };
        let time = text_field(label, time, self.problems.time.as_ref(), cx);
        let message = field(
            "Message to send",
            TextBox::of_lines("Message to send", &self.message, px(92.)),
            cx,
        )
        .children(
            self.problems
                .message
                .clone()
                .map(|message| problem("message", message, cx)),
        );
        let delete = self.schedule.map(|schedule| {
            delete_button("delete-schedule", "Delete", cx).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.delete(schedule, window, cx);
                },
            ))
        });
        div()
            .id("schedule-form")
            .v_flex()
            .size_full()
            .overflow_y_scroll()
            .gap(px(14.))
            .px(px(14.))
            .py(px(6.))
            .child(text_field(
                "Name",
                &self.name,
                self.problems.name.as_ref(),
                cx,
            ))
            .child(message)
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(field("Repeats", self.repeats(cx), cx).flex_1())
                    .child(time.flex_1()),
            )
            .children(self.day(cx))
            .child(self.pause(cx))
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .children(delete)
                    .child(div().flex_1())
                    .child(
                        quiet_button("cancel-schedule", "Cancel", cx)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Done))),
                    )
                    .child(
                        main_button("save-schedule", "Save", cx)
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use runtime_protocol::id::Timestamp;
    use workspaces_protocol::record::{Repeats, Schedule};

    use super::{describe, read_date, read_minute, read_time};

    fn text(repeats: Repeats, minute: u16) -> String {
        describe(&Schedule {
            name: String::new(),
            message: String::new(),
            repeats,
            minute,
            since: Timestamp(0),
            is_paused: false,
        })
    }

    #[test]
    fn a_schedule_is_told_with_its_time_zone() {
        assert_eq!(text(Repeats::Weekdays, 540), "Weekdays at 09:00 UTC");
        assert_eq!(text(Repeats::Weekly(6), 5), "Every Sunday at 00:05 UTC");
        assert_eq!(
            text(Repeats::Monthly(1), 540),
            "First day of each month at 09:00 UTC"
        );
        assert_eq!(text(Repeats::Hourly, 135), "Every hour, 15 minutes past");
        let day = read_date("2026-12-31").unwrap_or_default();
        assert_eq!(
            text(Repeats::Once(day), 540),
            "31 December 2026 at 09:00 UTC"
        );
    }

    #[test]
    fn a_paused_schedule_says_so_after_its_time() {
        let schedule = Schedule {
            name: String::new(),
            message: String::new(),
            repeats: Repeats::Monthly(1),
            minute: 540,
            since: Timestamp(0),
            is_paused: true,
        };
        assert_eq!(
            describe(&schedule),
            "First day of each month at 09:00 UTC, paused"
        );
    }

    #[test]
    fn only_a_time_of_the_day_is_taken() {
        assert_eq!(read_time("9:05"), Ok(545));
        for wrong in ["", "9", "24:00", "12:60", "noon"] {
            assert!(read_time(wrong).is_err(), "{wrong}");
        }

        assert!(read_minute("60").is_err());
        assert!(read_date("31 December").is_err());
    }
}
