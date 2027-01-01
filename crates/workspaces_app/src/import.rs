//! Imports assistants and projects from Mycelium.

use std::time::Duration;

use gpui_kit::{
    component::{
        Disableable, StyledExt, WindowExt, button::Button, checkbox::Checkbox, input::InputState,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    command::{Command, Reply as RuntimeReply},
    id::GroupId,
    import::{Request as RuntimeRequest, SignIn},
};
use ui_appearance::{
    FormDialog, GROUP_COLOURS, GROUP_ICONS, WIDE_DIALOG, busy, field, footer, group_symbol,
    palette, problem, sign_in_steps, spoken, working,
};
use ui_chat::chats::{Chats, Membership};
use workspaces_protocol::{
    import::{Answer, Choice, Found, FoundAssistant, FoundProject, Noted, Of, Outcome},
    message::{Reply, Request},
};

use crate::{
    controls::{main_button, quiet_button, row, select, text, text_field},
    icons::{self, icon},
    menu::pick,
    servers::{ODD_ANSWER, Servers},
    widgets::{assistant_picture, heading, note, one_line, symbol},
};

const NAME: &str = "Import from Mycelium";
const LONGEST_LIST: Pixels = px(420.);
const PICTURE: Pixels = px(26.);
/// A narrower window has what is said about something below its name.
const FITS_BESIDE: Pixels = px(560.);
const READ_AGAIN: Duration = Duration::from_secs(1);

enum Stage {
    Looking,
    /// The person enters the address, or does the steps of a sign-in that waits.
    SigningIn(SignIn),
    TooOld,
    Failed(SharedString),
    Choosing(Found),
    Imported(Outcome),
}

struct ImportDialog {
    chats: Entity<Chats>,
    servers: Entity<Servers>,
    stage: Stage,
    /// Of the Mycelium that this machine is signed in to.
    host: Option<String>,
    address: Entity<InputState>,
    address_problem: Option<SharedString>,
    choice: Choice,
    error: Option<SharedString>,
    /// What was asked last. A new question ends the wait for it.
    asking: Option<Task<()>>,
    is_busy: bool,
}

pub fn open_import(
    chats: Entity<Chats>,
    servers: Entity<Servers>,
    window: &mut Window,
    cx: &mut App,
) {
    let address =
        cx.new(|cx| InputState::new(window, cx).placeholder("https://mycelium.example.com"));
    let view = cx.new(|cx| {
        let mut dialog = ImportDialog {
            chats,
            servers,
            stage: Stage::Looking,
            host: None,
            address,
            address_problem: None,
            choice: Choice::default(),
            error: None,
            asking: None,
            is_busy: false,
        };
        dialog.ask_runtime(RuntimeRequest::Read, cx);
        dialog
    });
    let (named, submit) = (view.downgrade(), view.clone());
    let name = move |cx: &App| {
        let dialog = named.upgrade();
        dialog.map_or_else(|| NAME.into(), |dialog| dialog.read(cx).name())
    };
    FormDialog::that_renames(name).width(WIDE_DIALOG).open(
        view,
        move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
        window,
        cx,
    );
}

impl ImportDialog {
    fn name(&self) -> SharedString {
        match &self.stage {
            Stage::Imported(outcome) => format!("{} imported", outcome.imported).into(),
            _ => NAME.into(),
        }
    }

    /// Asks Runtime about the sign-in, and goes on as soon as there is one.
    fn ask_runtime(&mut self, request: RuntimeRequest, cx: &mut Context<Self>) {
        let command = Command::ImportChats(request);
        let answer = self.chats.read(cx).connection().request(command);
        self.asking = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match answer {
                    Ok(RuntimeReply::ChatImport(status)) => this.follow(status.sign_in, cx),
                    Ok(_) => this.stage = Stage::Failed(ODD_ANSWER.into()),
                    Err(error) if matches!(this.stage, Stage::SigningIn(_)) => {
                        this.address_problem = Some(error.to_string().into());
                    }
                    Err(error) => this.stage = Stage::Failed(error.to_string().into()),
                }

                cx.notify();
            });
        }));
        cx.notify();
    }

    fn follow(&mut self, sign_in: SignIn, cx: &mut Context<Self>) {
        match &sign_in {
            SignIn::SignedIn { address } => {
                let host = address
                    .split_once("://")
                    .map_or(&**address, |(_, host)| host);
                self.host = Some(host.to_owned());
                self.look(cx);
                return;
            }
            SignIn::Waiting(_) => {
                self.asking = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(READ_AGAIN).await;
                    let _ = this.update(cx, |this, cx| {
                        this.ask_runtime(RuntimeRequest::Read, cx);
                    });
                }));
            }
            SignIn::Failed(reason) => self.address_problem = Some(reason.clone().into()),
            SignIn::SignedOut => {}
        }

        self.host = None;
        self.stage = Stage::SigningIn(sign_in);
    }

    fn ask_server(&mut self, request: Request, cx: &mut Context<Self>) {
        let answer = self
            .servers
            .update(cx, |servers, cx| servers.ask_home(request, cx));
        self.asking = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match answer {
                    Ok(Reply::Import(answer)) => this.take(answer),
                    Ok(_) => this.fail(ODD_ANSWER.into()),
                    Err(reason) => this.fail(reason.into()),
                }

                cx.notify();
            });
        }));
        cx.notify();
    }

    fn take(&mut self, answer: Answer) {
        self.stage = match answer {
            Answer::SignedOut => {
                self.host = None;
                Stage::SigningIn(SignIn::SignedOut)
            }
            Answer::MyceliumIsTooOld => Stage::TooOld,
            Answer::Found(found) => {
                self.choice = everything_new(&found);
                Stage::Choosing(found)
            }
            Answer::Imported(outcome) => Stage::Imported(outcome),
        };
    }

    /// What the person chose stays, to try again.
    fn fail(&mut self, reason: SharedString) {
        if matches!(self.stage, Stage::Choosing(_)) {
            self.error = Some(reason);
        } else {
            self.stage = Stage::Failed(reason);
        }
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        self.stage = Stage::Looking;
        self.error = None;
        self.ask_server(Request::FindToImport, cx);
    }

    fn sign_in(&mut self, cx: &mut Context<Self>) {
        let address = self.address.read(cx).value().trim().to_owned();
        if address.is_empty() {
            self.address_problem = Some("Enter the address of Mycelium".into());
            cx.notify();
            return;
        }

        self.address_problem = None;
        self.is_busy = true;
        self.ask_runtime(RuntimeRequest::SignIn { address }, cx);
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        if self.chosen() == 0 {
            self.error = Some("Choose at least one assistant or project".into());
            cx.notify();
            return;
        }

        self.error = None;
        self.is_busy = true;
        self.ask_server(Request::Import(self.choice.clone()), cx);
    }

    fn chosen(&self) -> usize {
        self.choice.assistants.len() + self.choice.projects.len()
    }

    /// Does what the main button does, if there is one.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy || !window.has_active_dialog(cx) {
            return;
        }

        match &self.stage {
            Stage::SigningIn(SignIn::Waiting(_)) | Stage::Looking => {}
            Stage::SigningIn(_) => self.sign_in(cx),
            Stage::TooOld => self.ask_runtime(RuntimeRequest::CancelSignIn, cx),
            Stage::Failed(_) => {
                self.stage = Stage::Looking;
                self.ask_runtime(RuntimeRequest::Read, cx);
            }
            Stage::Choosing(found) if is_empty(found) => window.close_dialog(cx),
            Stage::Choosing(_) => self.import(cx),
            Stage::Imported(_) => window.close_dialog(cx),
        }
    }

    fn action(&self, label: impl Into<SharedString>, cx: &mut Context<Self>) -> Button {
        let button = main_button("go-on", label, cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        busy(button, self.is_busy)
    }

    fn from(&self, cx: &App) -> Div {
        let name: SharedString = match &self.host {
            Some(host) => format!("Mycelium, {host}").into(),
            None => "Mycelium".into(),
        };
        let button = select("from", "From", None, name.clone(), cx);
        field(
            "From",
            pick("From", button, vec![(name, (), true)], |(), _, _| {}),
            cx,
        )
    }

    fn assistant(&self, found: &FoundAssistant, is_narrow: bool, cx: &mut Context<Self>) -> Div {
        let id = found.id;
        let is_chosen = self.choice.assistants.contains(&id);
        let tick = Checkbox::new(ElementId::Name(format!("assistant-{id}").into()))
            .accessibility_label(found.name.clone())
            .checked(is_chosen)
            .on_change(cx.listener(move |this, _: &bool, _, cx| {
                if !this.choice.assistants.remove(&id) {
                    this.choice.assistants.insert(id);
                }

                this.error = None;
                cx.notify();
            }));
        let counts = [
            counted(found.files, "file"),
            counted(found.schedules, "schedule"),
        ];
        let counts: Vec<String> = counts.into_iter().flatten().collect();
        let detail = match found.is_here {
            true => "Already here".to_owned(),
            false => counts.join(", "),
        };
        let picture = assistant_picture(&found.icon, &found.colour, PICTURE, cx);
        line(cx).child(tick).child(picture).child(
            parts(is_narrow)
                .child(one_line(found.name.clone()).when(!is_narrow, |name| name.flex_1()))
                .child(muted(detail, cx)),
        )
    }

    fn project(&self, found: &FoundProject, is_narrow: bool, cx: &mut Context<Self>) -> Div {
        let id = found.id;
        let is_chosen = self.choice.projects.contains(&id);
        let tick = Checkbox::new(ElementId::Name(format!("project-{id}").into()))
            .accessibility_label(found.name.clone())
            .checked(is_chosen)
            .disabled(found.machines.is_empty())
            .on_change(cx.listener(move |this, _: &bool, _, cx| {
                if !this.choice.projects.remove(&id) {
                    this.choice.projects.insert(id);
                }

                this.error = None;
                cx.notify();
            }));
        let detail = if found.machines.is_empty() {
            "Not on a machine here".to_owned()
        } else if found.is_here {
            "Already here".to_owned()
        } else {
            found.machines.join(", ")
        };
        line(cx)
            .child(tick)
            .child(self.project_picture(found.group, cx))
            .child(
                parts(is_narrow)
                    .child(one_line(found.name.clone()).when(!is_narrow, |name| name.flex_1()))
                    .child(muted(detail, cx)),
            )
    }

    /// A group that is not here yet looks as an import makes it.
    fn project_picture(&self, group: Option<GroupId>, cx: &App) -> Div {
        let known = match self.chats.read(cx).network() {
            Membership::In(network) => network.group(group),
            Membership::Unknown | Membership::Alone => None,
        };
        let size = px(18.);
        let picture = if known.is_none() && group.is_some() {
            group_symbol(GROUP_ICONS[0].0, GROUP_COLOURS[0].0, cx)
                .size(text(size, cx))
                .flex_none()
        } else {
            symbol(known.map(|known| (group, known)), size, cx)
        };
        div()
            .flex()
            .flex_none()
            .justify_center()
            .w(text(PICTURE, cx))
            .child(picture)
    }

    fn found(&self, found: &Found, is_narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        if is_empty(found) {
            let nothing = note("nothing", "There is nothing to import");
            return nothing.text_color(palette(cx).muted).into_any_element();
        }

        let assistants: Vec<Div> = found
            .assistants
            .iter()
            .map(|found| self.assistant(found, is_narrow, cx))
            .collect();
        let projects: Vec<Div> = found
            .projects
            .iter()
            .map(|found| self.project(found, is_narrow, cx))
            .collect();
        let parts = [("Assistants", assistants), ("Projects", projects)];
        let parts = parts.into_iter().filter(|(_, rows)| !rows.is_empty());
        let parts: Vec<Div> = parts
            .map(|(name, rows)| div().v_flex().child(heading(name, cx)).children(rows))
            .collect();
        list("found")
            .gap(px(14.))
            .children(parts)
            .into_any_element()
    }

    fn result(&self, outcome: &Outcome, is_narrow: bool, cx: &App) -> Option<AnyElement> {
        let rows = outcome.notes.iter().enumerate();
        let mut rows: Vec<AnyElement> = rows
            .map(|(place, noted)| self.noted(place, noted, is_narrow, cx).into_any_element())
            .collect();
        if !outcome.left_out.is_empty() {
            let others = sentences(&outcome.left_out);
            let others = spoken(warning(&others, cx), "left-out", Role::Label, others);
            rows.push(others.min_h(row(px(40.), cx)).into_any_element());
        }

        (!rows.is_empty()).then(|| list("result").children(rows).into_any_element())
    }

    fn noted(&self, place: usize, noted: &Noted, is_narrow: bool, cx: &App) -> Div {
        let picture = match &noted.of {
            Of::Assistant { icon, colour } => {
                assistant_picture(icon, colour, PICTURE, cx).into_any_element()
            }
            Of::Project { group } => self.project_picture(*group, cx).into_any_element(),
        };
        let said = sentences(&noted.notes);
        let label = format!("{}: {said}", noted.name);
        let said = warning(&said, cx)
            .min_w_0()
            .when(!is_narrow, |said| said.flex_1());
        let name = one_line(noted.name.clone()).when(!is_narrow, |name| {
            name.w(text(px(150.), cx)).flex_shrink_0()
        });
        line(cx)
            .child(picture)
            .child(parts(is_narrow).child(name).child(spoken(
                said,
                ("noted", place),
                Role::Label,
                label,
            )))
    }
}

impl Render for ImportDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_narrow = window.viewport_size().width < FITS_BESIDE;
        let (content, action, leave) = match &self.stage {
            Stage::Looking => {
                let looking = working("looking", "Looking for assistants and projects", cx);
                (Some(looking.into_any_element()), None, Some("Cancel"))
            }
            Stage::SigningIn(SignIn::Waiting(page)) => {
                let code = page.code.as_ref().map(|code| code.expose());
                let steps = sign_in_steps(page.address.expose(), code, cx).into_any_element();
                (Some(steps), None, Some("Cancel"))
            }
            Stage::SigningIn(_) => {
                let problem = self.address_problem.as_ref();
                let address = text_field("Address", &self.address, problem, cx);
                let action = self.action("Sign in", cx);
                (
                    Some(address.into_any_element()),
                    Some(action),
                    Some("Cancel"),
                )
            }
            Stage::TooOld => {
                let old = "This Mycelium has to be updated before it can be imported from. \
                    Then sign in again";
                let old = problem("too-old", old, cx).into_any_element();
                let action = self.action("Sign in again", cx);
                (Some(old), Some(action), Some("Cancel"))
            }
            Stage::Failed(reason) => {
                let reason = problem("failed", reason.clone(), cx).into_any_element();
                let action = self.action("Try again", cx);
                (Some(reason), Some(action), Some("Cancel"))
            }
            Stage::Choosing(found) if is_empty(found) => {
                (Some(self.found(found, is_narrow, cx)), None, Some("Close"))
            }
            Stage::Choosing(found) => {
                let label = match self.chosen() {
                    0 => "Import".to_owned(),
                    chosen => format!("Import {chosen}"),
                };
                let action = self.action(label, cx);
                (
                    Some(self.found(found, is_narrow, cx)),
                    Some(action),
                    Some("Cancel"),
                )
            }
            Stage::Imported(outcome) => {
                let result = self.result(outcome, is_narrow, cx);
                (result, Some(self.action("Done", cx)), None)
            }
        };
        let from = (!matches!(self.stage, Stage::Imported(_))).then(|| self.from(cx));
        let error = self.error.clone().map(|it| problem("import", it, cx));
        let leave = leave.map(|label| {
            quiet_button("leave", label, cx).on_click(|_, window, cx| window.close_dialog(cx))
        });
        div()
            .v_flex()
            .gap(px(14.))
            .children(from)
            .children(content)
            .children(error)
            .child(footer().mt(px(2.)).children(leave).children(action))
    }
}

/// Without what is here already, or has no folder on a machine here.
fn everything_new(found: &Found) -> Choice {
    let assistants = found.assistants.iter().filter(|found| !found.is_here);
    let projects = found.projects.iter();
    let projects = projects.filter(|found| !found.is_here && !found.machines.is_empty());
    Choice {
        assistants: assistants.map(|found| found.id).collect(),
        projects: projects.map(|found| found.id).collect(),
    }
}

fn is_empty(found: &Found) -> bool {
    found.assistants.is_empty() && found.projects.is_empty()
}

fn list(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .v_flex()
        .max_h(LONGEST_LIST)
        .overflow_y_scroll()
}

fn line(cx: &App) -> Div {
    div()
        .h_flex()
        .min_h(row(px(40.), cx))
        .py(px(4.))
        .gap(px(12.))
}

/// Holds a name and what is said about it.
fn parts(is_narrow: bool) -> Div {
    let parts = div().flex_1().min_w_0();
    if is_narrow {
        parts.v_flex()
    } else {
        parts.h_flex().gap(px(12.))
    }
}

fn muted(said: String, cx: &App) -> Div {
    div()
        .flex_none()
        .text_size(text(px(13.), cx))
        .text_color(palette(cx).muted)
        .child(said)
}

fn warning(said: &str, cx: &App) -> Div {
    let colours = *palette(cx);
    div()
        .h_flex()
        .gap_2()
        .text_size(text(px(13.), cx))
        .text_color(colours.muted)
        .child(
            icon(icons::WARNING)
                .size_4()
                .flex_none()
                .text_color(colours.warning),
        )
        .child(div().min_w_0().child(said.to_owned()))
}

/// One stands without a full stop.
fn sentences(notes: &[String]) -> String {
    match notes {
        [one] => one.clone(),
        many => {
            let many = many.iter().map(|note| format!("{note}."));
            many.collect::<Vec<_>>().join(" ")
        }
    }
}

fn counted(number: usize, what: &str) -> Option<String> {
    let end = if number == 1 { "" } else { "s" };
    (number > 0).then(|| format!("{number} {what}{end}"))
}
