//! Starts a new network on this computer from a backup.

use std::collections::BTreeMap;

use gpui_kit::{
    component::{
        StyledExt,
        input::{InputEvent, InputState},
    },
    *,
};
use runtime_client::Answer;
use runtime_protocol::{
    backup::{Request, Restore, Snapshot, Storage},
    command::{Command, Reply},
    mcp::Secret,
};
use ui_appearance::{
    busy, field, main_button, pick, problem, quiet_button, select, text_field,
    times::date_and_time, unavailable,
};

use crate::{
    backup::{listed, names},
    first_run::question,
    network::Network,
    storage_form::{Field, Problem, StorageForm, error_of, typed},
    widgets::{caution, now},
};

const MINUTE: u64 = 60 * 1000;

/// The person wants none of this.
pub struct GoBack;

/// What was found with the storage it was found in.
struct Found {
    storage: Storage,
    snapshots: Vec<Snapshot>,
    /// The newest one that is to come back.
    chosen: Snapshot,
}

pub struct RestoreForm {
    network: Entity<Network>,
    name: Entity<InputState>,
    storage: StorageForm,
    key: Entity<InputState>,
    found: Option<Found>,
    problem: Option<Problem>,
    is_waiting: bool,
}

impl EventEmitter<GoBack> for RestoreForm {}

impl RestoreForm {
    pub fn new(
        network: Entity<Network>,
        name: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let storage = StorageForm::new(String::new(), None, window, cx);
        let key = cx.new(|cx| InputState::new(window, cx).masked(true));
        for input in storage.inputs().into_iter().chain([&name, &key]) {
            cx.subscribe(input, |this, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } => this.go_on(cx),
                InputEvent::Change => cx.notify(),
                InputEvent::Focus | InputEvent::Blur => {}
            })
            .detach();
        }

        storage
            .repository
            .update(cx, |repository, cx| repository.focus(window, cx));
        Self {
            network,
            name,
            storage,
            key,
            found: None,
            problem: None,
            is_waiting: false,
        }
    }

    fn go_on(&mut self, cx: &mut Context<Self>) {
        if self.is_waiting {
            return;
        }

        cx.notify();
        let (request, storage) = match self.request(cx) {
            Ok(request) => request,
            Err(problem) => {
                self.problem = Some(problem);
                return;
            }
        };
        self.problem = None;
        self.is_waiting = true;
        let answer = self.network.read(cx).request(Command::Backup(request));
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.show(answer, storage, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn request(&self, cx: &App) -> Result<(Request, Storage), Problem> {
        let name = typed(&self.name, cx);
        if name.is_empty() {
            return Err((Field::ComputerName, "Enter a name for this computer".into()));
        }

        if let Some(found) = &self.found {
            let restore = Request::Restore(Restore {
                name,
                storage: found.storage.clone(),
                network: found.chosen.network.clone(),
                until: found.chosen.at,
            });
            return Ok((restore, found.storage.clone()));
        }

        let entered = self.storage.read(cx)?;
        let key = typed(&self.key, cx);
        if key.is_empty() {
            let error = "Enter the encryption key of the backup";
            return Err((Field::EncryptionKey, error.into()));
        }

        let storage = Storage {
            login: entered.login(),
            repository: entered.repository,
            encryption_key: Secret::new(key),
        };
        Ok((Request::FindSnapshots(storage.clone()), storage))
    }

    fn show(&mut self, answer: Answer, storage: Storage, cx: &mut Context<Self>) {
        match answer {
            Ok(Reply::Snapshots(snapshots)) => {
                self.is_waiting = false;
                match snapshots.iter().max_by_key(|snapshot| snapshot.at).cloned() {
                    Some(chosen) => {
                        self.found = Some(Found {
                            storage,
                            snapshots,
                            chosen,
                        });
                    }
                    None => {
                        let error = "This repository has no backup of Mycelium Runtime. \
                            Check the address";
                        self.problem = Some((Field::Repository, error.into()));
                    }
                }
            }
            Ok(_) => self.network.update(cx, Network::refresh),
            Err(error) => {
                self.is_waiting = false;
                self.problem = Some((Field::Whole, error.to_string().into()));
            }
        }
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        self.problem = None;
        if self.found.take().is_none() {
            cx.emit(GoBack);
        }

        cx.notify();
    }

    fn buttons(&self, label: &'static str, cx: &mut Context<Self>) -> Div {
        let go_on =
            main_button("go-on", label, cx).on_click(cx.listener(|this, _, _, cx| this.go_on(cx)));
        let back = unavailable(
            quiet_button("back", "Back", cx)
                .on_click(cx.listener(|this, _, _, cx| this.go_back(cx))),
            self.is_waiting,
        );
        div()
            .flex()
            .gap_2()
            .child(busy(go_on, self.is_waiting))
            .child(back)
    }

    fn whole_problem(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let error = error_of(self.problem.as_ref(), Field::Whole)?;
        Some(problem("restore", error.clone(), cx))
    }

    fn storage_step(&self, cx: &mut Context<Self>) -> Div {
        let error = |of: Field| error_of(self.problem.as_ref(), of);
        div()
            .v_flex()
            .gap(px(18.))
            .child(text_field(
                "Name of this computer",
                &self.name,
                error(Field::ComputerName),
                cx,
            ))
            .children(self.storage.fields(self.problem.as_ref(), cx))
            .child(text_field(
                "Encryption key",
                &self.key,
                error(Field::EncryptionKey),
                cx,
            ))
            .children(self.whole_problem(cx))
            .child(self.buttons("Find snapshots", cx))
    }

    fn time_step(&self, found: &Found, cx: &mut Context<Self>) -> Div {
        let label = "Go back to";
        let form = cx.entity();
        let choose = move |chosen, _: &mut Window, cx: &mut App| {
            form.update(cx, |form, cx| {
                if let Some(found) = &mut form.found {
                    found.chosen = chosen;
                }

                cx.notify();
            });
        };
        let chosen = date_and_time(found.chosen.at.0, &now());
        let options: Vec<_> = times(&found.snapshots)
            .into_iter()
            .map(|(time, snapshot)| {
                let is_chosen = snapshot == found.chosen;
                (time, snapshot, is_chosen)
            })
            .collect();
        let time = pick(
            select("go-back-to", label, None, chosen, cx),
            options,
            choose,
        );
        let restored = found.snapshots.iter().filter(|snapshot| {
            snapshot.network == found.chosen.network && snapshot.at <= found.chosen.at
        });
        let machines = names(restored.map(|snapshot| &snapshot.machine_name));
        let warning = format!(
            "This starts a new network. If {} still works, join it instead, or the same chats could \
             run twice.",
            listed(&machines, "or"),
        );
        div()
            .v_flex()
            .gap(px(18.))
            .child(field(label, time, cx))
            .child(caution("restore-warning", warning, cx))
            .children(self.whole_problem(cx))
            .child(self.buttons("Restore", cx))
    }
}

impl Render for RestoreForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let step = match &self.found {
            None => self.storage_step(cx),
            Some(found) => self.time_step(found, cx),
        };
        div()
            .v_flex()
            .gap(px(18.))
            .child(question("Restore from a backup", cx))
            .child(step)
    }
}

/// The minutes that have snapshots, newest first, with the last snapshot that each
/// network made in it.
fn times(snapshots: &[Snapshot]) -> Vec<(SharedString, Snapshot)> {
    let mut newest = BTreeMap::new();
    for snapshot in snapshots {
        let minute = (snapshot.at.0 / MINUTE, &snapshot.network);
        let of_minute = newest.entry(minute).or_insert(snapshot);
        if of_minute.at < snapshot.at {
            *of_minute = snapshot;
        }
    }

    let times = newest.into_values().rev();
    times
        .map(|snapshot| {
            let time = date_and_time(snapshot.at.0, &now());
            (time.into(), snapshot.clone())
        })
        .collect()
}
