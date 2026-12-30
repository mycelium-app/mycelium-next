//! Imports chats from Mycelium, or from the agents on this machine.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    rc::Rc,
    time::Duration,
};

use gpui_kit::{
    component::{
        Icon, StyledExt, WindowExt, button::Button, checkbox::Checkbox, input::InputState,
        progress::Progress,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    command::{Command, Reply},
    id::GroupId,
    import::{
        Collection, FILES, Found, PICTURES, Place, Problem, ProblemKind, QUEUED_MESSAGES, Request,
        Run, RunState, SignIn, Source, Start, Status, TOOL_OUTPUTS, UNKNOWN_QUEUE,
    },
};
use ui_appearance::{
    GROUP_COLOURS, GROUP_ICONS, WIDE_DIALOG, busy, field, footer, group_symbol, icon_button,
    main_button, no_group_symbol, palette, pick, problem, quiet_button, select, spoken, text_field,
    times::day,
};

use crate::{
    icons::{self, icon},
    network::Network,
    sign_in::{steps, working},
    theme,
    widgets::{DialogTitle, is_closing, now, row},
};

/// The space that a dialog has on its left and right, which its rows go through.
const PADDING: Pixels = px(16.);
const LONGEST_LIST: Pixels = px(380.);
const READ_AGAIN: Duration = Duration::from_secs(10);
const READ_AGAIN_SOON: Duration = Duration::from_secs(1);
const UNKNOWN_ANSWER: &str = "Runtime gave an answer this app does not know. Update this app";

/// The import of this machine, as Runtime last said. It goes on without this app.
pub struct Import {
    network: Entity<Network>,
    /// `None` until Runtime has said.
    status: Option<Status>,
    /// Reads the status and then waits. The page starts it again while it shows.
    reading: Option<Task<()>>,
}

impl Import {
    pub fn new(network: Entity<Network>) -> Self {
        Self {
            network,
            status: None,
            reading: None,
        }
    }

    pub fn keep_reading(&mut self, cx: &mut Context<Self>) {
        if self.reading.is_some() {
            return;
        }

        let read = Command::ImportChats(Request::Read);
        let answer = self.network.read(cx).request(read);
        self.reading = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let Ok(wait) = this.update(cx, |this, cx| {
                if let Ok(Reply::ChatImport(status)) = answer {
                    this.status = Some(status);
                    cx.notify();
                }

                if this.is_changing() {
                    READ_AGAIN_SOON
                } else {
                    READ_AGAIN
                }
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

    fn is_changing(&self) -> bool {
        let is_waiting = matches!(self.sign_in(), SignIn::Waiting(_));
        is_waiting || self.run().is_some_and(is_running)
    }

    fn sign_in(&self) -> &SignIn {
        let status = self.status.as_ref();
        status.map_or(&SignIn::SignedOut, |status| &status.sign_in)
    }

    fn run(&self) -> Option<&Run> {
        self.status.as_ref()?.run.as_ref()
    }

    /// Returns what went wrong, for a person to read.
    fn ask(&mut self, request: Request, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let answer = self.network.read(cx).request(Command::ImportChats(request));
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                if let Ok(Reply::ChatImport(status)) = &answer {
                    this.status = Some(status.clone());
                }

                cx.notify();
            });
            match answer {
                Ok(_) => Ok(()),
                Err(error) => Err(error.to_string().into()),
            }
        })
    }

    /// Opens the dialog. Missing until Runtime has said that it can import.
    pub fn button(import: &Entity<Self>, cx: &App) -> Option<Button> {
        let status = import.read(cx).status.as_ref()?;
        let running = status.run.as_ref().filter(|run| is_running(run));
        let label = running.map_or_else(
            || "Import chats".to_owned(),
            |run| format!("Importing {} of {}", run.done, run.total),
        );
        let import = import.clone();
        let button = quiet_button("import-chats", label, cx);
        Some(button.on_click(move |_, window, cx| ImportDialog::open(import.clone(), window, cx)))
    }
}

fn is_running(run: &Run) -> bool {
    run.state == RunState::Running
}

/// What Runtime found at the chosen source.
enum Offer {
    NotAsked,
    Looking,
    Chats(Vec<Collection>),
    Failed(SharedString),
}

struct ImportDialog {
    import: Entity<Import>,
    network: Entity<Network>,
    source: Source,
    address: Entity<InputState>,
    address_error: Option<SharedString>,
    offer: Offer,
    /// The IDs of the ticked chats.
    chosen: BTreeSet<String>,
    /// The place of the collection whose chats are shown.
    inside: Option<usize>,
    /// Where the chats of an agent go.
    into: Option<GroupId>,
    error: Option<SharedString>,
    /// What Runtime was asked to do last. A new question ends the wait for it.
    asking: Option<Task<()>>,
    is_busy: bool,
}

impl ImportDialog {
    fn open(import: Entity<Import>, window: &mut Window, cx: &mut App) {
        let network = import.read(cx).network.clone();
        let view = cx.new(|cx| {
            cx.observe(&import, |this: &mut Self, _, cx| this.follow(cx))
                .detach();
            let address = cx
                .new(|cx| InputState::new(window, cx).placeholder("https://mycelium.example.com"));
            let mut dialog = Self {
                import,
                network,
                source: Source::Mycelium,
                address,
                address_error: None,
                offer: Offer::NotAsked,
                chosen: BTreeSet::new(),
                inside: None,
                into: None,
                error: None,
                asking: None,
                is_busy: false,
            };
            dialog.follow(cx);
            dialog
        });
        let (titled, submit, closed) = (view.downgrade(), view.clone(), view.clone());
        let named = view.downgrade();
        let address = view.read(cx).address.clone();
        let needs_address = view.read(cx).needs_address(cx);
        let title = move |cx: &App| {
            let dialog = titled.upgrade();
            dialog.map_or_else(div, |dialog| dialog.read(cx).title(&dialog, cx))
        };
        let name = move |cx: &App| {
            named.upgrade().map_or_else(
                || "Import chats".into(),
                |dialog| SharedString::from(dialog.read(cx).heading(cx)),
            )
        };
        DialogTitle::Changing(Rc::new(name), Rc::new(title))
            .form()
            .width(WIDE_DIALOG)
            .on_close(move |cx| closed.update(cx, |this, cx| this.leave(cx)))
            .open(
                view,
                move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
                window,
                cx,
            );
        if needs_address {
            address.update(cx, |address, cx| address.focus(window, cx));
        }
    }

    fn needs_address(&self, cx: &App) -> bool {
        let import = self.import.read(cx);
        let is_signed_out = matches!(import.sign_in(), SignIn::SignedOut | SignIn::Failed(_));
        self.source == Source::Mycelium && import.run().is_none() && is_signed_out
    }

    /// Looks for chats as soon as the person has signed in.
    fn follow(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if self.source != Source::Mycelium {
            return;
        }

        let is_signed_in = matches!(self.import.read(cx).sign_in(), SignIn::SignedIn { .. });
        match self.offer {
            Offer::NotAsked if is_signed_in => self.look(cx),
            _ if !is_signed_in => self.forget_offer(),
            _ => {}
        }
    }

    fn forget_offer(&mut self) {
        self.offer = Offer::NotAsked;
        self.chosen.clear();
        self.inside = None;
    }

    /// Gives up a sign-in and a list of chats that nothing uses.
    fn leave(&mut self, cx: &mut Context<Self>) {
        self.asking = None;
        let import = self.import.read(cx);
        let is_idle = !import.run().is_some_and(is_running);
        let has_login = matches!(
            import.sign_in(),
            SignIn::Waiting(_) | SignIn::SignedIn { .. }
        );
        if is_idle && (has_login || matches!(self.offer, Offer::Looking)) {
            self.import
                .update(cx, |import, cx| import.ask(Request::CancelSignIn, cx))
                .detach();
        }
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        self.forget_offer();
        self.offer = Offer::Looking;
        self.error = None;
        let find = Command::ImportChats(Request::Find(self.source.clone()));
        let answer = self.network.read(cx).request(find);
        self.asking = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.offer = match answer {
                    Ok(Reply::ChatsToImport(found)) => Offer::Chats(found),
                    Ok(_) => Offer::Failed(UNKNOWN_ANSWER.into()),
                    Err(error) => Offer::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn choose_source(&mut self, source: Source, cx: &mut Context<Self>) {
        if self.source == source {
            return;
        }

        self.source = source;
        self.asking = None;
        self.is_busy = false;
        self.error = None;
        self.forget_offer();
        match self.source {
            Source::Mycelium => self.follow(cx),
            Source::Agent(_) => self.look(cx),
        }
    }

    fn ask(
        &mut self,
        request: Request,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Result<(), SharedString>, &mut Context<Self>) + 'static,
    ) {
        self.is_busy = true;
        self.error = None;
        let done = self.import.update(cx, |import, cx| import.ask(request, cx));
        self.asking = Some(cx.spawn(async move |this, cx| {
            let done = done.await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                then(this, done, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn sign_in(&mut self, cx: &mut Context<Self>) {
        let address = self.address.read(cx).value().trim().to_owned();
        if address.is_empty() {
            self.address_error = Some("Enter the address of Mycelium".into());
            cx.notify();
            return;
        }

        self.address_error = None;
        self.ask(Request::SignIn { address }, cx, |this, asked, _| {
            this.address_error = asked.err();
        });
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.chosen.is_empty() {
            self.error = Some("Choose at least one chat".into());
            cx.notify();
            return;
        }

        let start = match &self.source {
            Source::Mycelium => Start::Mycelium {
                chats: self
                    .chosen
                    .iter()
                    .filter_map(|it| it.parse().ok())
                    .collect(),
            },
            Source::Agent(harness) => Start::Agent {
                harness: harness.clone(),
                sessions: self.chosen.clone(),
                group: self.into,
            },
        };
        self.ask(Request::Start(start), cx, |this, started, _| {
            this.error = started.err();
        });
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.import
            .update(cx, |import, cx| import.ask(Request::Dismiss, cx))
            .detach();
        window.close_dialog(cx);
    }

    /// Does what the primary button does, if there is one.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy || is_closing(window, cx) {
            return;
        }

        let import = self.import.read(cx);
        if let Some(run) = import.run() {
            if !is_running(run) {
                self.dismiss(window, cx);
            }

            return;
        }

        if self.inside.take().is_some() {
            cx.notify();
            return;
        }

        let needs_address = self.needs_address(cx);
        match self.offer {
            _ if needs_address => self.sign_in(cx),
            Offer::Chats(ref collections) if !collections.is_empty() => self.start(cx),
            Offer::Failed(_) => self.look(cx),
            Offer::NotAsked | Offer::Looking | Offer::Chats(_) => {}
        }
    }

    fn collection(&self) -> Option<&Collection> {
        match &self.offer {
            Offer::Chats(collections) => collections.get(self.inside?),
            _ => None,
        }
    }

    fn tick(&mut self, chats: Vec<String>, on: bool, cx: &mut Context<Self>) {
        self.error = None;
        for chat in chats {
            if on {
                self.chosen.insert(chat);
            } else {
                self.chosen.remove(&chat);
            }
        }

        cx.notify();
    }

    fn heading(&self, cx: &App) -> String {
        match self.import.read(cx).run() {
            Some(run) if is_running(run) => "Importing chats".to_owned(),
            Some(run) => {
                let total = chats(run.total);
                format!("{} of {total} imported", run.imported)
            }
            None => self.collection().map_or_else(
                || "Import chats".to_owned(),
                |collection| place_name(&collection.place),
            ),
        }
    }

    fn title(&self, dialog: &Entity<Self>, cx: &App) -> Div {
        let has_run = self.import.read(cx).run().is_some();
        let Some(collection) = self.collection().filter(|_| !has_run) else {
            return div().child(self.heading(cx));
        };

        let colours = *palette(cx);
        let dialog = dialog.clone();
        let back = icon_button("back", icons::BACK, "Back to the groups", cx);
        let back = back.on_click(move |_, _, cx| {
            dialog.update(cx, |this, cx| {
                this.inside = None;
                cx.notify();
            });
        });
        div()
            .h_flex()
            .w_full()
            .gap_2()
            .child(back)
            .child(self.name(&collection.place, cx).flex_1())
            .child(
                div()
                    .flex_none()
                    .text_size(theme::small_text(cx))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(colours.muted)
                    .child("Last used, UTC"),
            )
    }

    fn name(&self, place: &Place, cx: &App) -> Div {
        let name = place_name(place);
        let picture = match place {
            Place::NoGroup => Some(self.group_picture(None, cx)),
            Place::Group { group, .. } => Some(self.group_picture(Some(*group), cx)),
            Place::Folder(_) => None,
        };
        let is_folder = picture.is_none();
        div()
            .h_flex()
            .gap(px(7.))
            .min_w_0()
            .children(picture)
            .child(div().min_w_0().child(name))
            .when(is_folder, |this| this.font_family(theme::code_font(cx)))
    }

    /// A group that is not here yet looks as an import makes it.
    fn group_picture(&self, group: Option<GroupId>, cx: &App) -> Icon {
        if group.is_none() {
            return no_group_symbol(cx);
        }

        let groups = self.network.read(cx).groups();
        let known = groups.iter().find(|(id, _)| *id == group);
        match known {
            Some((_, known)) => group_symbol(&known.icon, &known.colour, cx),
            None => group_symbol(GROUP_ICONS[0].0, GROUP_COLOURS[0].0, cx),
        }
    }

    fn source_name(&self, source: &Source, cx: &App) -> SharedString {
        let network = self.network.read(cx);
        match source {
            Source::Mycelium => match self.import.read(cx).sign_in() {
                SignIn::SignedIn { address } => {
                    let host = address
                        .split_once("://")
                        .map_or(&**address, |(_, host)| host);
                    format!("Mycelium, {host}").into()
                }
                _ => "Mycelium".into(),
            },
            Source::Agent(harness) => {
                let machine = network.this_machine();
                let machine = machine.map_or("this computer", |machine| machine.name.as_str());
                format!("{} on {machine}", network.harness_name(harness)).into()
            }
        }
    }

    fn sources(&self, cx: &mut Context<Self>) -> Div {
        let agents = self.import.read(cx).status.iter();
        let agents = agents.flat_map(|status| status.agents.clone());
        let sources = std::iter::once(Source::Mycelium).chain(agents.map(Source::Agent));
        let options = sources.map(|source| (self.source_name(&source, cx), source));
        let options: Vec<(SharedString, Source, bool)> = options
            .map(|(name, source)| (name, source.clone(), source == self.source))
            .collect();
        let button = select("from", "From", None, self.source_name(&self.source, cx), cx);
        let choose = cx.listener(|this, source: &Source, _, cx| {
            this.choose_source(source.clone(), cx);
        });
        let menu = pick(button, options, move |source, window, cx| {
            choose(&source, window, cx);
        });
        let from = field("From", menu, cx).flex_1().min_w_0();
        let into = matches!(self.source, Source::Agent(_)).then(|| self.group_choice(cx));
        div().flex().gap_3().child(from).children(into)
    }

    fn group_choice(&self, cx: &mut Context<Self>) -> Div {
        let groups = self.network.read(cx).groups().into_iter();
        let groups = groups.filter(|(id, _)| id.is_some());
        let groups = groups.map(|(id, group)| (group.name.into(), id));
        let no_group = std::iter::once((SharedString::from("No Group"), None));
        let options: Vec<(SharedString, Option<GroupId>, bool)> = groups
            .chain(no_group)
            .map(|(name, id)| (name, id, id == self.into))
            .collect();
        let name = options.iter().find(|(_, _, is_chosen)| *is_chosen);
        let name = name.map(|(name, ..)| name.clone()).unwrap_or_default();
        let picture = Some(self.group_picture(self.into, cx));
        let button = select("into", "Into group", picture, name, cx);
        let choose = cx.listener(|this, group: &Option<GroupId>, _, cx| {
            this.into = *group;
            cx.notify();
        });
        let menu = pick(button, options, move |group, window, cx| {
            choose(&group, window, cx);
        });
        field("Into group", menu, cx).flex_1().min_w_0()
    }

    fn collections(&self, collections: &[Collection], cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        if collections.is_empty() {
            let text = "There are no chats here";
            let nothing = div().text_color(colours.muted).child(text);
            return spoken(nothing, "nothing", Role::Status, text).into_any_element();
        }

        let rows = collections.iter().enumerate().map(|(place, collection)| {
            let name = place_name(&collection.place);
            let ids: Vec<String> = collection.chats.iter().map(|it| it.id.clone()).collect();
            let ticked = ids.iter().filter(|id| self.chosen.contains(*id)).count();
            let is_new = matches!(collection.place, Place::Group { is_new: true, .. });
            let tick = Checkbox::new(("collection", place))
                .accessibility_label(name.clone())
                .checked(ticked == ids.len())
                .indeterminate(ticked > 0 && ticked < ids.len())
                .on_change(cx.listener(move |this, on: &bool, _, cx| {
                    this.tick(ids.clone(), *on, cx);
                }));
            let open = icon_button(
                ("open", place),
                icons::RIGHT,
                format!("Choose single chats of {name}"),
                cx,
            );
            let open = open.on_click(cx.listener(move |this, _, _, cx| {
                this.inside = Some(place);
                this.error = None;
                cx.notify();
            }));
            let quiet = |text: String| div().flex_none().text_color(colours.muted).child(text);
            let is_group = !matches!(collection.place, Place::Folder(_));
            let shown = self.name(&collection.place, cx).flex_1();
            row(cx)
                .px(PADDING)
                .child(tick)
                .child(shown.when(is_group, |this| this.font_weight(FontWeight::SEMIBOLD)))
                .when(is_new, |this| this.child(quiet("New group".to_owned())))
                .child(quiet(chats(collection.chats.len())).w(ui_appearance::text(px(90.), cx)))
                .child(open)
        });
        let rows: Vec<Div> = rows.collect();
        list("collections", rows, cx).into_any_element()
    }

    fn single_chats(&self, found: &[Found], cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let rows = found.iter().enumerate().map(|(place, chat)| {
            let title = chat_title(&chat.title);
            let id = chat.id.clone();
            let tick = Checkbox::new(("chat", place))
                .accessibility_label(title.clone())
                .checked(self.chosen.contains(&chat.id))
                .on_change(cx.listener(move |this, on: &bool, _, cx| {
                    this.tick(vec![id.clone()], *on, cx);
                }));
            let last_used = chat.last_used.map(|at| day(at.0, &now()));
            row(cx)
                .px(PADDING)
                .child(tick)
                .child(div().flex_1().min_w_0().child(title))
                .children(
                    last_used.map(|day| div().flex_none().text_color(colours.muted).child(day)),
                )
        });
        let rows: Vec<Div> = rows.collect();
        list("chats", rows, cx).into_any_element()
    }

    fn progress(&self, run: &Run, cx: &mut Context<Self>) -> Div {
        let colours = *palette(cx);
        let label = format!("{} of {}", run.done, chats(run.total));
        let percent = run.done as f32 * 100. / run.total.max(1) as f32;
        let shown = div().text_color(colours.muted).child(label.clone());
        let bar = Progress::new("imported")
            .value(percent)
            .h(px(6.))
            .accessibility_label("Chats imported");
        let on = quiet_button("in-background", "Continue in the background", cx)
            .on_click(|_, window, cx| window.close_dialog(cx));
        let stop = quiet_button("stop", "Stop", cx).on_click(cx.listener(|this, _, _, cx| {
            this.ask(Request::Stop, cx, |this, stopped, _| {
                this.error = stopped.err();
            });
        }));
        div()
            .v_flex()
            .gap(px(14.))
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(spoken(shown, "progress", Role::Label, label))
                    .child(bar),
            )
            .children(self.error.clone().map(|it| problem("stop", it, cx)))
            .child(
                footer()
                    .mt(px(2.))
                    .child(on)
                    .child(busy(stop, self.is_busy)),
            )
    }

    fn result(&self, run: &Run, cx: &mut Context<Self>) -> Div {
        let reason = match &run.state {
            RunState::Failed(reason) => Some(problem("import", reason.clone(), cx)),
            _ => None,
        };
        let problems = run.problems.iter().enumerate();
        let rows: Vec<Div> = problems
            .map(|(place, problem)| shown_problem(place, problem, cx))
            .collect();
        let rows = (!rows.is_empty()).then(|| list("problems", rows, cx));
        let done = main_button("done", "Done", cx)
            .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .children(reason)
            .children(rows)
            .child(footer().mt(px(2.)).child(done))
    }

    fn choice(&self, cx: &mut Context<Self>) -> Div {
        let submit = |id: &'static str, label: String, cx: &mut Context<Self>| {
            let button = main_button(id, label, cx)
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
            busy(button, self.is_busy)
        };
        if let Some(collection) = self.collection() {
            let use_these = submit("use", "Use these chats".to_owned(), cx);
            return div()
                .v_flex()
                .gap(px(14.))
                .child(self.single_chats(&collection.chats, cx))
                .child(footer().mt(px(2.)).child(use_these));
        }

        let sign_in = match self.source {
            Source::Mycelium => self.import.read(cx).sign_in().clone(),
            Source::Agent(_) => SignIn::SignedOut,
        };
        let is_agent = matches!(self.source, Source::Agent(_));
        let (content, action) = match (&sign_in, &self.offer) {
            (SignIn::Waiting(page), _) => (steps(page, cx).into_any_element(), None),
            (SignIn::SignedOut | SignIn::Failed(_), _) if !is_agent => {
                let failed = match &sign_in {
                    SignIn::Failed(reason) => Some(SharedString::from(reason.clone())),
                    _ => None,
                };
                let error = self.address_error.clone().or(failed);
                let address = text_field("Address", &self.address, error.as_ref(), cx);
                let action = submit("sign-in", "Sign in".to_owned(), cx);
                (address.into_any_element(), Some(action))
            }
            (_, Offer::NotAsked | Offer::Looking) => {
                let looking = working("looking", "Looking for chats", cx);
                (looking.into_any_element(), None)
            }
            (_, Offer::Failed(reason)) => {
                let reason = problem("offer", reason.clone(), cx);
                let action = submit("again", "Try again".to_owned(), cx);
                (reason.into_any_element(), Some(action))
            }
            (_, Offer::Chats(collections)) => {
                let label = match self.chosen.len() {
                    0 => "Import chats".to_owned(),
                    count => format!("Import {}", chats(count)),
                };
                let action = (!collections.is_empty()).then(|| submit("start", label, cx));
                (self.collections(collections, cx), action)
            }
        };
        let error = self.error.clone().map(|it| problem("choice", it, cx));
        let has_nothing = matches!(&self.offer, Offer::Chats(found) if found.is_empty());
        let (id, label) = match has_nothing {
            true => ("close", "Close"),
            false => ("cancel", "Cancel"),
        };
        let leave = quiet_button(id, label, cx).on_click(cx.listener(|this, _, window, cx| {
            this.leave(cx);
            window.close_dialog(cx);
        }));
        div()
            .v_flex()
            .gap(px(14.))
            .child(self.sources(cx))
            .child(content)
            .children(error)
            .child(footer().mt(px(2.)).child(leave).children(action))
    }
}

impl Render for ImportDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let run = self.import.read(cx).run().cloned();
        let content = match run {
            Some(run) if is_running(&run) => self.progress(&run, cx),
            Some(run) => self.result(&run, cx),
            None => self.choice(cx),
        };

        spoken(content, "import-dialog", Role::Group, self.heading(cx))
    }
}

/// Rows from one side of the dialog to the other.
fn list(id: &'static str, rows: Vec<Div>, cx: &App) -> Stateful<Div> {
    div()
        .id(id)
        .v_flex()
        .mx(-PADDING)
        .max_h(LONGEST_LIST)
        .overflow_y_scroll()
        .border_b_1()
        .border_color(palette(cx).line)
        .children(rows)
}

fn shown_problem(place: usize, problem: &Problem, cx: &App) -> Div {
    let colours = *palette(cx);
    let title = chat_title(&problem.title);
    let (text, picture_colour, colour) = match &problem.kind {
        ProblemKind::AlreadyHereAndDifferent => (
            "Already here and different".to_owned(),
            colours.bad,
            colours.bad,
        ),
        ProblemKind::Failed(reason) => (reason.clone(), colours.bad, colours.bad),
        ProblemKind::LeftOut(counts) => (left_out(counts), colours.warning, colours.muted),
    };
    let label = format!("{title}: {text}");
    let result = div()
        .flex()
        .items_start()
        .gap(px(7.))
        .w(ui_appearance::text(px(240.), cx))
        .flex_none()
        .text_color(colour)
        .child(
            icon(icons::WARNING)
                .size_4()
                .flex_none()
                .text_color(picture_colour),
        )
        .child(div().min_w_0().child(text));
    row(cx)
        .px(PADDING)
        .py(px(6.))
        .child(div().flex_1().min_w_0().child(title))
        .child(spoken(result, ("problem", place), Role::Label, label))
}

/// "Left out 2 queued messages, 31 tool outputs".
fn left_out(counts: &BTreeMap<String, usize>) -> String {
    let kinds = [
        (PICTURES, "picture"),
        (FILES, "file"),
        (QUEUED_MESSAGES, "queued message"),
        (TOOL_OUTPUTS, "tool output"),
    ];
    let kinds = kinds.into_iter().filter_map(|(kind, name)| {
        let count = *counts.get(kind)?;
        Some(counted(count, name))
    });
    let kinds: Vec<String> = kinds.collect();
    let known = (!kinds.is_empty()).then(|| format!("Left out {}", kinds.join(", ")));
    let is_unknown = counts.contains_key(UNKNOWN_QUEUE);
    let unknown = is_unknown.then(|| "May have left out queued messages".to_owned());
    let sentences: Vec<String> = known.into_iter().chain(unknown).collect();
    sentences.join(". ")
}

fn chats(count: usize) -> String {
    counted(count, "chat")
}

fn counted(count: usize, name: &str) -> String {
    let end = if count == 1 { "" } else { "s" };
    format!("{count} {name}{end}")
}

fn chat_title(title: &str) -> String {
    let title = title.trim();
    if title.is_empty() {
        return "Untitled chat".to_owned();
    }

    title.to_owned()
}

fn place_name(place: &Place) -> String {
    match place {
        Place::NoGroup => "No Group".to_owned(),
        Place::Group { name, .. } => name.clone(),
        Place::Folder(folder) => from_home(folder),
    }
}

/// Runtime is on the same machine, so the home folder is the same.
fn from_home(folder: &str) -> String {
    let home = env::home_dir().filter(|home| home.parent().is_some());
    let inside = home.and_then(|home| {
        let inside = std::path::Path::new(folder).strip_prefix(home).ok()?;
        Some(inside.display().to_string())
    });
    match inside {
        Some(inside) if inside.is_empty() => "~".to_owned(),
        Some(inside) => format!("~/{inside}"),
        None => folder.to_owned(),
    }
}
