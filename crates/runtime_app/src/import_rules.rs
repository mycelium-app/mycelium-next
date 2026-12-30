//! Imports the rules that groups have in Mycelium for the tools of MCP servers.

use std::{collections::BTreeSet, rc::Rc};

use gpui_kit::{
    component::{StyledExt, WindowExt, checkbox::Checkbox},
    *,
};
use runtime_protocol::{
    command::{Command, Reply},
    id::GroupId,
    import::{
        ImportedRules, OpenedTools, Place, Request, RuleCollection, RuleProblem, RuleProblemKind,
        SignIn, Source,
    },
};
use ui_appearance::{
    WIDE_DIALOG, busy, field, footer, main_button, palette, pick, problem, quiet_button, select,
    spoken, working,
};

use crate::{
    import::{
        Import, PADDING, SignInForm, UNKNOWN_ANSWER, counted, list, name, place_name, problem_row,
        source_name,
    },
    network::Network,
    widgets::{DialogTitle, is_closing, row},
};

/// How wide the text about the rules of a server is.
const SAID: Pixels = px(372.);

enum Offer {
    NotAsked,
    Looking,
    Rules(Vec<RuleCollection>),
    Failed(SharedString),
}

pub(crate) struct RulesDialog {
    import: Entity<Import>,
    network: Entity<Network>,
    sign_in: Entity<SignInForm>,
    offer: Offer,
    /// The groups whose rules are asked for. `None` is No Group.
    chosen: BTreeSet<Option<GroupId>>,
    result: Option<ImportedRules>,
    error: Option<SharedString>,
    /// What Runtime was asked to do last. A new question ends the wait for it.
    asking: Option<Task<()>>,
    is_busy: bool,
}

impl RulesDialog {
    pub(crate) fn open(import: Entity<Import>, window: &mut Window, cx: &mut App) {
        let network = import.read(cx).network.clone();
        let followed = import.clone();
        let view = cx.new(|cx| {
            let sign_in = cx.new(|cx| SignInForm::new(followed, window, cx));
            cx.observe(&import, |this: &mut Self, _, cx| this.follow(cx))
                .detach();
            cx.observe(&sign_in, |_, _, cx| cx.notify()).detach();
            let mut dialog = Self {
                import,
                network,
                sign_in,
                offer: Offer::NotAsked,
                chosen: BTreeSet::new(),
                result: None,
                error: None,
                asking: None,
                is_busy: false,
            };
            dialog.follow(cx);
            dialog
        });
        let (titled, submit, closed) = (view.downgrade(), view.clone(), view.clone());
        let named = view.downgrade();
        let sign_in = view.read(cx).sign_in.clone();
        let needs_address = sign_in.read(cx).needs_address(cx);
        let title = move |cx: &App| {
            let dialog = titled.upgrade();
            dialog.map_or_else(div, |dialog| div().child(dialog.read(cx).heading()))
        };
        let name = move |cx: &App| {
            named.upgrade().map_or_else(
                || "Import rules".into(),
                |dialog| SharedString::from(dialog.read(cx).heading()),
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
            sign_in.update(cx, |form, cx| form.focus(window, cx));
        }
    }

    /// Looks for rules as soon as the person has signed in.
    fn follow(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if self.result.is_some() {
            return;
        }

        let is_signed_in = matches!(self.import.read(cx).sign_in(), SignIn::SignedIn { .. });
        match self.offer {
            Offer::NotAsked if is_signed_in => self.look(cx),
            _ if !is_signed_in => self.forget(),
            _ => {}
        }
    }

    fn forget(&mut self) {
        self.offer = Offer::NotAsked;
        self.chosen.clear();
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        self.forget();
        self.offer = Offer::Looking;
        self.error = None;
        let find = Command::ImportChats(Request::FindRules);
        let answer = self.network.read(cx).request(find);
        self.asking = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.offer = match answer {
                    Ok(Reply::RulesToImport(found)) => Offer::Rules(found),
                    Ok(_) => Offer::Failed(UNKNOWN_ANSWER.into()),
                    Err(error) => Offer::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.chosen.is_empty() {
            self.error = Some("Choose at least one group".into());
            cx.notify();
            return;
        }

        self.is_busy = true;
        self.error = None;
        let groups = self.chosen.clone();
        let ask = Command::ImportChats(Request::ImportRules { groups });
        let answer = self.network.read(cx).request(ask);
        self.asking = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match answer {
                    Ok(Reply::RulesImported(result)) => this.result = Some(result),
                    Ok(_) => this.error = Some(UNKNOWN_ANSWER.into()),
                    Err(error) => this.error = Some(error.to_string().into()),
                }

                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Gives up a sign-in and a list of rules that nothing uses, and leaves a running
    /// import to Runtime.
    fn leave(&mut self, cx: &mut Context<Self>) {
        if let Some(asking) = self.asking.take() {
            asking.detach();
        }

        if self.is_busy || self.result.is_some() {
            return;
        }

        let has_login = matches!(
            self.import.read(cx).sign_in(),
            SignIn::Waiting(_) | SignIn::SignedIn { .. }
        );
        let is_looking = matches!(self.offer, Offer::Looking);
        if has_login || is_looking {
            let cancel = self
                .import
                .update(cx, |import, cx| import.ask(Request::CancelSignIn, cx));
            cancel.detach();
        }
    }

    fn tick(&mut self, group: Option<GroupId>, on: bool, cx: &mut Context<Self>) {
        self.error = None;
        if on {
            self.chosen.insert(group);
        } else {
            self.chosen.remove(&group);
        }

        cx.notify();
    }

    /// How many rules the ticked groups have.
    fn ticked(&self, collections: &[RuleCollection]) -> usize {
        let ticked = collections
            .iter()
            .filter(|collection| self.chosen.contains(&group_of(&collection.place)));
        ticked.map(|collection| collection.rules).sum()
    }

    /// Does what the primary button does, if there is one.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy || is_closing(window, cx) {
            return;
        }

        if self.result.is_some() {
            window.close_dialog(cx);
            return;
        }

        let needs_address = self.sign_in.read(cx).needs_address(cx);
        match self.offer {
            _ if needs_address => self.sign_in.update(cx, |form, cx| form.submit(cx)),
            Offer::Rules(ref collections) if !collections.is_empty() => self.start(cx),
            Offer::Failed(_) => self.look(cx),
            Offer::NotAsked | Offer::Looking | Offer::Rules(_) => {}
        }
    }

    fn heading(&self) -> String {
        match &self.result {
            Some(result) => format!("{} of {} imported", result.imported, rules(result.total)),
            None => "Import rules".to_owned(),
        }
    }

    fn source(&self, cx: &App) -> Div {
        let network = self.network.read(cx);
        let import = self.import.read(cx);
        let current = source_name(&Source::Mycelium, import, network);
        let button = select("from", "From", None, current.clone(), cx);
        let options = vec![(current, (), true)];
        let menu = pick(button, options, |(), _, _| ());
        field("From", menu, cx).flex_1().min_w_0()
    }

    fn collections(
        &self,
        collections: &[RuleCollection],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        if collections.is_empty() {
            let said = "There are no rules here";
            let nothing = div().text_color(colours.muted).child(said);
            return spoken(nothing, "nothing", Role::Status, said).into_any_element();
        }

        let rows = collections.iter().enumerate().map(|(place, collection)| {
            let key = group_of(&collection.place);
            let label = place_name(&collection.place);
            let is_new = matches!(collection.place, Place::Group { is_new: true, .. });
            let tick = Checkbox::new(("rules", place))
                .accessibility_label(label.clone())
                .checked(self.chosen.contains(&key))
                .on_change(cx.listener(move |this, on: &bool, _, cx| this.tick(key, *on, cx)));
            let mut parts: Vec<String> = Vec::new();
            if is_new {
                parts.push("New group".to_owned());
            }

            parts.push(counted(collection.rules, "rule"));
            if collection.servers > 0 {
                parts.push(counted(collection.servers, "server"));
            }

            let counts = parts.join(", ");
            let numbers = div()
                .flex_none()
                .text_color(colours.muted)
                .whitespace_nowrap()
                .child(counts.clone());
            let numbers = spoken(numbers, ("counts", place), Role::Label, counts);
            let shown = name(&collection.place, self.network.read(cx), cx).flex_1();
            row(cx)
                .px(PADDING)
                .child(tick)
                .child(shown.font_weight(FontWeight::SEMIBOLD))
                .child(numbers)
        });
        let rows: Vec<Div> = rows.collect();
        list("rules", rows, window, cx).into_any_element()
    }

    fn choice(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let submit = |id: &'static str, label: String, is_busy: bool, cx: &mut Context<Self>| {
            let button = main_button(id, label, cx)
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
            busy(button, is_busy)
        };
        let (signing_in, needs_address, is_signing_in) = {
            let form = self.sign_in.read(cx);
            (form.content(cx), form.needs_address(cx), form.is_busy)
        };
        let (content, action) = match signing_in {
            Some(content) => {
                let action = needs_address
                    .then(|| submit("sign-in", "Sign in".to_owned(), is_signing_in, cx));
                (content, action)
            }
            None => match &self.offer {
                Offer::NotAsked | Offer::Looking => {
                    let looking = working("looking", "Looking for rules", cx);
                    (looking.into_any_element(), None)
                }
                Offer::Failed(reason) => {
                    let reason = problem("offer", reason.clone(), cx);
                    let action = submit("again", "Try again".to_owned(), self.is_busy, cx);
                    (reason.into_any_element(), Some(action))
                }
                Offer::Rules(collections) => {
                    let label = match self.ticked(collections) {
                        0 => "Import rules".to_owned(),
                        count => format!("Import {}", rules(count)),
                    };
                    let action =
                        (!collections.is_empty()).then(|| submit("start", label, self.is_busy, cx));
                    (self.collections(collections, window, cx), action)
                }
            },
        };
        let error = self.error.clone().map(|it| problem("choice", it, cx));
        let has_nothing = matches!(&self.offer, Offer::Rules(found) if found.is_empty());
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
            .child(self.source(cx))
            .child(content)
            .children(error)
            .child(footer().mt(px(2.)).child(leave).children(action))
    }
}

impl Render for RulesDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.result {
            Some(result) => finished(result, window, cx),
            None => self.choice(window, cx),
        };

        spoken(content, "import-rules-dialog", Role::Group, self.heading())
    }
}

fn group_of(place: &Place) -> Option<GroupId> {
    match place {
        Place::NoGroup | Place::Folder(_) => None,
        Place::Group { group, .. } => Some(*group),
    }
}

fn finished(result: &ImportedRules, window: &Window, cx: &App) -> Div {
    let colours = *palette(cx);
    let opened = result.opened.iter();
    let opened = opened.map(|opened| (&opened.place, &opened.server, no_longer_denied(opened)));
    let problems = result.problems.iter();
    let problems = problems.map(|problem| (&problem.place, &problem.server, became(problem)));
    let rows: Vec<Div> = opened
        .chain(problems)
        .enumerate()
        .map(|(number, (place, server, said))| {
            problem_row(
                format!("{}, {server}", place_name(place)),
                said,
                colours.warning,
                colours.muted,
                SAID,
                ("result", number),
                cx,
            )
        })
        .collect();
    let rows = (!rows.is_empty()).then(|| list("problems", rows, window, cx));
    let done = main_button("done", "Done", cx).on_click(|_, window, cx| window.close_dialog(cx));
    div()
        .v_flex()
        .gap(px(14.))
        .children(rows)
        .child(footer().mt(px(2.)).child(done))
}

/// Names every tool, because an agent may use it now.
fn no_longer_denied(opened: &OpenedTools) -> String {
    if opened.tools.is_empty() {
        return "Its tools are no longer denied".to_owned();
    }

    let count = counted(opened.tools.len(), "tool");
    let names = opened.tools.join(", ");
    let others = if opened.other_tools {
        " and its other tools"
    } else {
        ""
    };
    format!("{count} no longer denied: {names}{others}")
}

fn became(problem: &RuleProblem) -> String {
    let count = rules(problem.rules);
    match problem.kind {
        RuleProblemKind::NoServer => format!("Left out {count}: add the server first"),
        RuleProblemKind::SeveralServers => {
            format!("Left out {count}: several servers here match")
        }
        RuleProblemKind::AddressShortened => {
            format!("Left out {count}: Mycelium hides part of the address")
        }
        RuleProblemKind::KeptHere => {
            let tools = counted(problem.rules, "tool");
            format!("Kept the level set here for {tools}")
        }
        RuleProblemKind::FieldLimits => {
            format!("Made {count} stricter: Mycelium limits a field")
        }
        RuleProblemKind::EditedAnswers => {
            let tools = counted(problem.rules, "tool");
            format!("Denied {tools}: Runtime can't show you a response before the agent gets it")
        }
        RuleProblemKind::KindsOfModel => {
            format!("Made {count} stricter: Mycelium blocks some models")
        }
    }
}

fn rules(count: usize) -> String {
    counted(count, "rule")
}
