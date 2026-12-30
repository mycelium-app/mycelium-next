//! The backups of the control plane nodes, and how they are set up.

use std::{collections::BTreeSet, rc::Rc, time::Duration};

use gpui_kit::{
    base::ObservedElement,
    component::{
        StyledExt, WindowExt,
        button::{Button, ButtonVariants},
        input::{InputEvent, InputState},
    },
    prelude::FluentBuilder,
    *,
};
use jiff::{Timestamp as Moment, tz::TimeZone};
use runtime_client::Answer;
use runtime_protocol::{
    backup::{Request, Run, RunResult, SavedSettings, Settings, Status},
    command::{Command, Reply},
    id::{MachineId, Timestamp},
    mcp::Secret,
    settings::{self, Machine, SettingId},
};
use ui_appearance::{
    appearance, palette,
    times::{day, moment},
};
use uuid::Uuid;

use crate::{
    icons::{self, icon},
    import::Import,
    network::{Again, Link, Network, Refused},
    storage_form::{Field, Problem, StorageForm, error_of, typed},
    theme,
    widgets::{
        busy, cancel, caution, cell, dialog_button, dialog_footer, field, header, is_closing, now,
        open_dialog, pick, problem, row, select, spoken, state, text_box, text_field,
    },
};

const FORM_WIDTH: Pixels = px(580.);
const READ_AGAIN: Duration = Duration::from_secs(10);
const READ_AGAIN_SOON: Duration = Duration::from_secs(2);
/// How many times the page reads again soon after something was changed.
const READS_AFTER_CHANGE: u8 = 5;
const INTERVALS: [u32; 8] = [1, 2, 3, 4, 6, 8, 12, 24];
const USUAL_INTERVAL: u32 = 6;
const USUAL_KEEP: u32 = 30;
const HIDDEN: &str = "••••••••••••••••";

pub struct BackupPage {
    network: Entity<Network>,
    import: Entity<Import>,
    /// `None` until Runtime has said.
    status: Option<Status>,
    error: Option<SharedString>,
    /// Reads the status and then waits. The page starts it again while it shows.
    reading: Option<Task<()>>,
    soon: u8,
    is_asking: bool,
}

impl BackupPage {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |this, network, cx| {
            if this.error.is_some() && *network.read(cx).link() == Link::Connected {
                this.error = None;
                this.reading = None;
            }

            cx.notify();
        })
        .detach();
        let import = cx.new(|_| Import::new(network.clone()));
        cx.observe(&import, |_, _, cx| cx.notify()).detach();
        Self {
            network,
            import,
            status: None,
            error: None,
            reading: None,
            soon: 0,
            is_asking: false,
        }
    }

    fn keep_reading(&mut self, cx: &mut Context<Self>) {
        if self.reading.is_some() || self.is_asking {
            return;
        }

        let read = Command::Backup(Request::Read);
        let answer = self.network.read(cx).request(read);
        self.reading = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let Ok(wait) = this.update(cx, |this, cx| {
                cx.notify();
                this.show(answer)
            }) else {
                return;
            };
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                cx.notify();
            });
        }));
    }

    /// Returns when to read again.
    fn show(&mut self, answer: Answer) -> Duration {
        match answer {
            Ok(Reply::Backup(status)) => {
                self.status = Some(status);
                self.error = None;
            }
            Ok(_) => {}
            Err(error) => self.error = Some(error.to_string().into()),
        }

        let status = self.status.iter();
        let is_running = status.flat_map(|status| &status.running).next().is_some();
        let is_soon = is_running || self.soon > 0;
        self.soon = self.soon.saturating_sub(1);
        if is_soon { READ_AGAIN_SOON } else { READ_AGAIN }
    }

    fn read_again(&mut self, cx: &mut Context<Self>) {
        self.reading = None;
        self.soon = READS_AFTER_CHANGE;
        cx.notify();
    }

    /// Shows what this changes at once, and takes it back if Runtime refuses.
    fn ask(&mut self, request: Request, title: &'static str, cx: &mut Context<Self>) {
        let before = self.status.clone();
        if request == Request::TurnOff {
            self.status = Some(Status::default());
        }

        self.reading = None;
        self.is_asking = true;
        let again = request.clone();
        let answer = self.network.read(cx).request(Command::Backup(request));
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.is_asking = false;
                this.read_again(cx);
                let Err(error) = answer else {
                    return;
                };

                this.status = before;
                let page = cx.weak_entity();
                let again = Again::Ask(Rc::new(move |cx: &mut App| {
                    let request = again.clone();
                    let _ = page.update(cx, |page, cx| page.ask(request, title, cx));
                }));
                this.network.update(cx, |_, cx| {
                    cx.emit(Refused {
                        title: title.to_owned(),
                        message: error.to_string(),
                        again: Some(again),
                    });
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn actions(&self, status: &Status, cx: &mut Context<Self>) -> Vec<Button> {
        let open = cx.listener(|this, _, window, cx| {
            let saved = this.status.as_ref().and_then(|it| it.settings.clone());
            BackupForm::open(this.network.clone(), cx.entity(), saved, window, cx);
        });
        if status.settings.is_none() {
            let set_up = Button::new("set-up").primary().label("Set up backup");
            return vec![set_up.on_click(open)];
        }

        let is_busy = self.is_asking || !status.running.is_empty();
        let back_up = Button::new("back-up-now")
            .primary()
            .label("Back up now")
            .on_click(cx.listener(|this, _, _, cx| {
                this.ask(Request::BackUpNow, "The backup was not started", cx);
            }));
        vec![
            Button::new("settings")
                .secondary()
                .label("Settings")
                .on_click(open),
            busy(back_up, is_busy),
        ]
    }
}

impl Render for BackupPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.keep_reading(cx);
        self.import.update(cx, |import, cx| import.keep_reading(cx));
        let import = Import::button(&self.import, cx);
        let status = self.status.clone();
        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let left_out = left_out(network);
        let actions = status.as_ref().filter(|_| can_change);
        let actions = actions.map(|status| self.actions(status, cx));
        let error = self.error.clone();
        let settings = status.as_ref().and_then(|status| status.settings.as_ref());
        let shown = settings.map(|settings| {
            let status = status.clone().unwrap_or_default();
            div()
                .v_flex()
                .child(summary(settings, status.next, cx))
                .when(!left_out.is_empty(), |this| {
                    let warnings = left_out.into_iter().enumerate();
                    let warnings =
                        warnings.map(|(place, text)| caution(("left-out", place), text, cx));
                    this.child(
                        div()
                            .v_flex()
                            .gap_2()
                            .px(px(20.))
                            .pb(px(14.))
                            .children(warnings),
                    )
                })
                .child(runs(&status.runs, cx))
        });
        div()
            .v_flex()
            .size_full()
            .child(
                header("Backup", cx)
                    .children(import)
                    .children(actions.into_iter().flatten()),
            )
            .children(error.map(|error| {
                div()
                    .px(px(20.))
                    .pb(px(14.))
                    .child(problem("backup", error, cx))
            }))
            .child(
                div()
                    .id("backup")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(shown),
            )
    }
}

fn summary(settings: &SavedSettings, next: Option<Timestamp>, cx: &App) -> Div {
    let times = appearance(cx).times;
    let next = next.map_or_else(String::new, |next| moment(next.0, &now(), times));
    let shown = |label: &'static str, value: String| {
        field(label, div().truncate().child(value), cx)
            .flex_1()
            .min_w_0()
    };
    div()
        .flex()
        .gap_4()
        .px(px(20.))
        .pt_1()
        .pb(px(14.))
        .child(shown("Restic repository", settings.repository.clone()).flex_grow(2.))
        .child(shown("How often", interval(settings.every_hours)))
        .child(shown("Kept", format!("{} for each machine", settings.keep)))
        .child(shown("Next", next))
}

/// A sentence for each group whose chats no control plane node may have.
fn left_out(network: &Network) -> Vec<String> {
    let machine =
        |id: &MachineId| -> Option<Machine> { network.setting(&SettingId::Machine(id.clone())) };
    let groups = network.groups().into_iter();
    groups
        .filter_map(|(_, group)| {
            let machines: Vec<Machine> = group.machines.iter().filter_map(machine).collect();
            let is_backed_up = machines
                .iter()
                .any(|machine| machine.role == settings::Role::ControlPlane);
            if machines.is_empty() || is_backed_up {
                return None;
            }

            let names: Vec<String> = machines.into_iter().map(|machine| machine.name).collect();
            let are = if names.len() == 1 {
                "is a worker"
            } else {
                "are workers"
            };
            Some(format!(
                "Chats in {} are not backed up. They can only be on {}, which {are}.",
                group.name,
                listed(&names, "and"),
            ))
        })
        .collect()
}

/// "atlas", "atlas or orion", "atlas, orion or willow".
pub fn listed(names: &[String], word: &str) -> String {
    match names {
        [] => String::new(),
        [name] => name.clone(),
        [first @ .., last] => format!("{} {word} {last}", first.join(", ")),
    }
}

const SHARES: [f32; 5] = [1.5, 1., 1., 1., 1.3];

fn runs(runs: &[Run], cx: &App) -> impl IntoElement + use<> {
    let colours = *palette(cx);
    let titles = ["Snapshot, UTC", "Machine", "Size", "Added", "Result"];
    let titles = titles.into_iter().zip(SHARES);
    let titles = titles.map(|(title, share)| cell(share).child(title));
    let shown = runs
        .iter()
        .enumerate()
        .map(|(place, run)| shown_run(place, run, cx));
    div()
        .id("snapshots")
        .role(Role::Table)
        .aria_label("Snapshots")
        .v_flex()
        .when(!runs.is_empty(), |this| {
            this.child(
                row(cx)
                    .min_h(px(30.))
                    .border_t_0()
                    .text_size(theme::small_text(cx))
                    .text_color(colours.muted)
                    .children(titles),
            )
        })
        .children(shown)
}

fn shown_run(place: usize, run: &Run, cx: &App) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let at = start(run.at);
    let (size, added, said, result) = match &run.result {
        RunResult::Saved { size, added } => (
            bytes(*size),
            bytes(*added),
            "Saved",
            state(icons::CHECK, colours.good, "Saved").into_any_element(),
        ),
        RunResult::Failed { summary, detail } => (
            String::new(),
            String::new(),
            summary.as_str(),
            failure(place, summary.clone(), detail.clone(), cx).into_any_element(),
        ),
    };
    let label = format!("{at}, {}, {said}", run.machine_name);
    let at = div().font_weight(FontWeight::SEMIBOLD).child(at);
    let cells = [
        at.into_any_element(),
        run.machine_name.clone().into_any_element(),
        size.into_any_element(),
        added.into_any_element(),
        result,
    ];
    let cells = cells.into_iter().zip(SHARES);
    let cells = cells.map(|(content, share)| cell(share).child(content));
    spoken(row(cx).children(cells), ("run", place), Role::Row, label)
}

/// Opens what went wrong in full.
fn failure(place: usize, summary: String, detail: String, cx: &App) -> Button {
    let colours = *palette(cx);
    Button::new(("failure", place))
        .link()
        .px_0()
        .icon(icon(icons::WARNING))
        .label(summary.clone())
        .text_color(colours.bad)
        .on_click(move |_, window, cx| {
            let (summary, detail) = (summary.clone(), detail.clone());
            window.open_alert_dialog(cx, move |dialog, _, _| {
                dialog
                    .centered()
                    .title(summary.clone())
                    .description(detail.clone())
                    .ok_text("Close")
            });
        })
}

/// "28 December, 12:00" in UTC, with the year if it is another one.
pub fn start(at: Timestamp) -> String {
    let millisecond = i64::try_from(at.0).unwrap_or(i64::MAX);
    let clock = match Moment::from_millisecond(millisecond) {
        Ok(at) => at.to_zoned_datetime(TimeZone::UTC).strftime("%H:%M"),
        Err(_) => return "At an unknown time".to_owned(),
    };
    format!("{}, {clock}", day(at.0, &now()))
}

/// "2.31 GB", and without a fraction below that.
pub fn bytes(count: u64) -> String {
    const UNITS: [(&str, u64); 3] = [
        ("TB", 1_000_000_000_000),
        ("GB", 1_000_000_000),
        ("MB", 1_000_000),
    ];
    for (unit, size) in UNITS {
        let hundredths = u128::from(count) * 100 / u128::from(size);
        if hundredths >= 100 && unit == "MB" {
            return format!("{} MB", hundredths / 100);
        }

        if hundredths >= 100 {
            return format!("{}.{:02} {unit}", hundredths / 100, hundredths % 100);
        }
    }

    match count {
        0..1_000 => format!("{count} B"),
        _ => format!("{} kB", count / 1_000),
    }
}

fn interval(every_hours: u32) -> String {
    match every_hours {
        1 => "Every hour".to_owned(),
        24 => "Every day".to_owned(),
        hours => format!("Every {hours} hours"),
    }
}

fn new_key() -> String {
    Uuid::new_v4().to_string()
}

struct BackupForm {
    network: Entity<Network>,
    page: Entity<BackupPage>,
    is_first: bool,
    storage: StorageForm,
    /// `None` while the saved one stays.
    key: Option<Entity<InputState>>,
    every_hours: u32,
    keep: Entity<InputState>,
    problem: Option<Problem>,
    is_saving: bool,
}

impl BackupForm {
    fn open(
        network: Entity<Network>,
        page: Entity<BackupPage>,
        saved: Option<SavedSettings>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let is_first = saved.is_none();
        let saved = saved.unwrap_or_else(|| SavedSettings {
            repository: String::new(),
            login_name: None,
            every_hours: USUAL_INTERVAL,
            keep: USUAL_KEEP,
        });
        let view = cx.new(|cx| {
            let storage = StorageForm::new(saved.repository, saved.login_name, window, cx);
            for input in [&storage.repository, &storage.login_name] {
                cx.subscribe_in(input, window, |this: &mut Self, _, event, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.storage_changed(window, cx);
                    }
                })
                .detach();
            }

            let keep = saved.keep.to_string();
            let mut form = Self {
                network,
                page,
                is_first,
                storage,
                key: is_first.then(|| key_input(window, cx)),
                every_hours: saved.every_hours,
                keep: cx.new(|cx| InputState::new(window, cx).default_value(keep)),
                problem: None,
                is_saving: false,
            };
            form.storage_changed(window, cx);
            form
        });
        let submit = view.clone();
        let repository = view.read(cx).storage.repository.clone();
        let title = if is_first {
            "Set up backup"
        } else {
            "Backup settings"
        };
        open_dialog(
            title,
            FORM_WIDTH,
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            |_| {},
            window,
            cx,
        );
        repository.update(cx, |repository, cx| repository.focus(window, cx));
    }

    /// Shows whether the secret has to be entered again.
    fn storage_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_saved = self.storage.is_secret_saved(cx);
        let hint = if is_saved { HIDDEN } else { "" };
        self.storage
            .login_secret
            .update(cx, |secret, cx| secret.set_placeholder(hint, window, cx));
        cx.notify();
    }

    fn read(&self, cx: &App) -> Result<Settings, Problem> {
        let storage = self.storage.read(cx)?;
        let key = self.key.as_ref().map(|key| typed(key, cx));
        if key.as_ref().is_some_and(String::is_empty) {
            let error = "Enter an encryption key, or generate one";
            return Err((Field::EncryptionKey, error.into()));
        }

        let keep = typed(&self.keep, cx).parse().ok();
        let keep = keep.filter(|keep| *keep > 0).ok_or_else(|| {
            let error = "Enter how many snapshots to keep, such as 30";
            (Field::Keep, error.into())
        })?;
        Ok(Settings {
            repository: storage.repository,
            login_name: storage.login_name,
            login_secret: storage.login_secret,
            encryption_key: key.map(Secret::new),
            every_hours: self.every_hours,
            keep,
        })
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving || is_closing(window, cx) {
            return;
        }

        cx.notify();
        let settings = match self.read(cx) {
            Ok(settings) => settings,
            Err(problem) => {
                self.problem = Some(problem);
                return;
            }
        };
        self.problem = None;
        self.is_saving = true;
        let save = Command::Backup(Request::Save(settings));
        let answer = self.network.read(cx).request(save);
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.is_saving = false;
                cx.notify();
                this.page.update(cx, |page, cx| page.read_again(cx));
                match answer {
                    Ok(_) => window.close_dialog(cx),
                    Err(error) => this.problem = Some((Field::Whole, error.to_string().into())),
                }
            });
        })
        .detach();
    }

    fn key_field(&self, cx: &mut Context<Self>) -> Div {
        let colours = *palette(cx);
        let label = "Encryption key";
        let error = error_of(self.problem.as_ref(), Field::EncryptionKey);
        let control = div().flex().gap_2();
        let Some(key) = &self.key else {
            let hidden = div()
                .id("saved-key")
                .role(Role::Label)
                .aria_label("The encryption key is saved")
                .h_flex()
                .flex_1()
                .h(ui_appearance::row(px(32.), cx))
                .px(px(10.))
                .bg(colours.raised)
                .border_b_1()
                .border_color(colours.control)
                .child(HIDDEN);
            let replace = dialog_button("replace-key", "Replace", cx).on_click(cx.listener(
                |this, _, window, cx| {
                    this.key = Some(key_input(window, cx));
                    cx.notify();
                },
            ));
            return field(label, control.child(hidden).child(replace), cx);
        };

        let input = text_box(label, key, error.is_some(), cx).font_family(theme::code_font(cx));
        let (copied, generated) = (key.clone(), key.clone());
        let copy = dialog_button("copy-key", "Copy", cx)
            .icon(icon(icons::COPY))
            .on_click(move |_, _, cx| {
                let key = typed(&copied, cx);
                cx.write_to_clipboard(ClipboardItem::new_string(key));
            });
        let generate = dialog_button("generate-key", "Generate", cx)
            .icon(icon(icons::REFRESH))
            .on_click(move |_, window, cx| {
                generated.update(cx, |key, cx| key.set_value(new_key(), window, cx));
            });
        let control = control
            .child(input.flex_1().min_w_0())
            .child(copy)
            .child(generate);
        field(label, control, cx).children(error.cloned().map(|error| problem("key", error, cx)))
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let label = if self.is_first {
            "Start backing up"
        } else {
            "Save"
        };
        let save = Button::new("save")
            .primary()
            .label(label)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        let turn_off = Button::new("turn-off")
            .ghost()
            .label("Turn off backup")
            .on_click(cx.listener(|this, _, window, cx| {
                window.close_dialog(cx);
                this.page.update(cx, |page, cx| {
                    page.ask(Request::TurnOff, "Backup was not turned off", cx);
                });
            }));
        dialog_footer()
            .when(!self.is_first, |this| {
                this.child(turn_off).child(div().flex_1())
            })
            .child(cancel(cx))
            .child(busy(save, self.is_saving))
    }
}

impl Render for BackupForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let found = self.problem.as_ref();
        let intervals = INTERVALS.map(|hours| (interval(hours).into(), hours));
        let label = "How often";
        let form = cx.entity();
        let how_often = pick(
            select("how-often", label, interval(self.every_hours), cx),
            intervals.to_vec(),
            Some(self.every_hours),
            move |hours, _, cx| {
                form.update(cx, |form, cx| {
                    form.every_hours = hours;
                    cx.notify();
                });
            },
        );
        let kept = text_field(
            "Snapshots kept for each machine",
            &self.keep,
            error_of(found, Field::Keep),
            cx,
        );
        let key = self.key_field(cx);
        let footer = self.footer(cx);
        div()
            .v_flex()
            .gap_4()
            .children(self.storage.fields(found, cx))
            .child(key)
            .child(caution(
                "keep-key",
                "Keep a copy of this key outside Runtime. Nobody can open the backup without it.",
                cx,
            ))
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(field(label, how_often, cx).flex_1().min_w_0())
                    .child(kept.flex_1().min_w_0()),
            )
            .children(
                error_of(found, Field::Whole)
                    .cloned()
                    .map(|error| problem("backup-form", error, cx)),
            )
            .child(footer)
    }
}

/// Starts with a new key, so that nobody has to think of one.
fn key_input(window: &mut Window, cx: &mut App) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).default_value(new_key()))
}

/// The machines that these snapshots are of, by name.
pub fn names<'a>(machines: impl Iterator<Item = &'a String>) -> Vec<String> {
    let names: BTreeSet<&String> = machines.collect();
    names.into_iter().cloned().collect()
}
