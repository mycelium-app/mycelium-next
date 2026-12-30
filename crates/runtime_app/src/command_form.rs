//! Edits what one command may do.

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use gpui_kit::{
    component::{StyledExt, WindowExt, button::Button, checkbox::Checkbox, input::InputState},
    *,
};
use runtime_protocol::{
    client::RequestError,
    command::{Command, ErrorReason},
    id::{CommandSetId, MachineId, PolicyId},
    settings::{
        CommandRule, CommandSet, FolderUse, Login, LoginSource, Policy, RequestRule, Rule, Runner,
        SettingId, TokenLogin,
    },
};

use ui_appearance::{
    TextBox, WIDE_DIALOG, field, footer, icon_button, main_button, palette, pick, problem,
    quiet_button, select, small_icon_button, spoken, text_field,
};

use crate::{
    command_line_tools,
    command_rules::host_of,
    entries_form::{EntriesForm, Keep, Words},
    icons::{self, icon},
    network::{Changes, Network, set, without_command},
    origin::Origin,
    policies::{check_site, edit_folders, folders_name, whole_paths},
    theme,
    tool_rules::rule_select,
    widgets::{DialogTitle, all_of, code, confirm_delete, is_closing, numbered},
};

/// What the window and the dialog need above and below the fields.
const AROUND: Pixels = px(230.);
const EVERYTHING: &str = "Everything";
const METHODS: [(&str, &str); 6] = [
    ("Read", "GET"),
    ("Post", "POST"),
    ("Replace", "PUT"),
    ("Change", "PATCH"),
    ("Delete", "DELETE"),
    ("Anything", "*"),
];
const FILES: [(&str, Option<FolderUse>); 3] = [
    ("None", None),
    ("Chat's folder, read only", Some(FolderUse::Read)),
    ("Chat's folder only", Some(FolderUse::Change)),
];

const VARIABLES: Words<()> = Words {
    title: "Environment variables",
    entry: "Variable",
    add: "Add variable",
    missing: "a new variable",
    options: &[("", ())],
    check: |name| {
        let may_hold = |letter: char| letter.is_ascii_alphanumeric() || letter == '_';
        let is_name =
            name.chars().all(may_hold) && !name.starts_with(|it: char| it.is_ascii_digit());
        (!is_name).then_some("Enter only the name, like EXAMPLE_REGION")
    },
};

/// The command to edit, in a set that may not be saved yet.
#[derive(Clone)]
pub struct Draft {
    pub policy: PolicyId,
    pub id: CommandSetId,
    /// Runtime does not have the set yet.
    pub is_new: bool,
    /// As it was when the form opened.
    pub set: CommandSet,
    pub command: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoginKind {
    None,
    Token,
    KeyAgent,
}

#[derive(Clone, PartialEq, Eq)]
enum SignedIn {
    Checking,
    Yes,
    /// With what Runtime says to do.
    No(SharedString),
    /// The machine is offline or could not say.
    Unknown,
}

struct Request {
    number: usize,
    method: String,
    path: Entity<InputState>,
    rule: Rule,
    error: Option<SharedString>,
}

/// Gives a command its new rule, unless others changed the rule meanwhile. A new
/// set is added to the policy as well.
fn with_command(network: &Network, draft: &Draft, rule: &CommandRule) -> Option<Changes> {
    let id = SettingId::CommandSet(draft.id);
    let mut changes = Changes::new();
    let mut commands = if draft.is_new {
        let user = SettingId::Policy(draft.policy);
        let mut policy: Policy = network.setting(&user)?;
        policy.command_sets.insert(draft.id);
        changes.push(set(user, &policy));
        draft.set.clone()
    } else {
        network.setting::<CommandSet>(&id)?
    };
    let seen = draft.set.commands.get(&draft.command);
    if commands.commands.get(&draft.command) != seen {
        return None;
    }

    commands
        .commands
        .insert(draft.command.clone(), rule.clone());
    changes.push(set(id, &commands));
    Some(changes)
}

pub struct CommandForm {
    network: Entity<Network>,
    origin: Entity<Origin>,
    draft: Draft,
    others: BTreeSet<String>,
    rule: CommandRule,
    program: Entity<InputState>,
    program_error: Option<SharedString>,
    kind: LoginKind,
    token: Option<TokenLogin>,
    address: Entity<InputState>,
    address_error: Option<SharedString>,
    sites: Entity<InputState>,
    /// The sites stay in the form when the login is a token.
    has_sites: bool,
    sites_error: Option<SharedString>,
    /// How each machine is doing with the login.
    signed_in: Vec<(MachineId, SignedIn)>,
    /// How often the machines were asked. An answer to an earlier question is dropped.
    checks: usize,
    requests: Vec<Request>,
    numbers: usize,
}

impl CommandForm {
    /// Edits a command of a set that Runtime has.
    pub fn edit(
        network: Entity<Network>,
        policy: PolicyId,
        id: CommandSetId,
        command: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        let sets = network.read(cx).command_sets().into_iter();
        let mut sets = sets.filter(|(known, _)| *known == id);
        if let Some((_, set)) = sets.next() {
            let draft = Draft {
                policy,
                id,
                is_new: false,
                set,
                command: command.to_owned(),
            };
            Self::open(network, draft, window, cx);
        }
    }

    pub fn open(network: Entity<Network>, draft: Draft, window: &mut Window, cx: &mut App) {
        let Some(rule) = draft.set.commands.get(&draft.command).cloned() else {
            return;
        };

        let again = (network.clone(), draft.clone());
        let load = move |window: &mut Window, cx: &mut App| {
            let (network, draft) = again.clone();
            if draft.is_new {
                Self::open(network, draft, window, cx);
            } else {
                Self::edit(network, draft.policy, draft.id, &draft.command, window, cx);
            }
        };
        let origin = Origin::new(&network, load, cx);
        let view = cx.new(|cx| Self::new((network, origin), draft, rule, window, cx));
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let title = DialogTitle::Command(view.read(cx).draft.command.clone().into());
        let submit = view.clone();
        title.form().width(WIDE_DIALOG).open(
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            window,
            cx,
        );
    }

    fn new(
        (network, origin): (Entity<Network>, Entity<Origin>),
        draft: Draft,
        rule: CommandRule,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let known = network.read(cx);
        let mut policies = known.policies().into_iter();
        let policy = policies.find(|(id, _)| *id == draft.policy);
        let in_policy = policy.map(|(_, policy)| known.rules_of(&policy));
        let mut others: BTreeSet<String> = in_policy.unwrap_or_default().into_keys().collect();
        others.extend(draft.set.commands.keys().cloned());
        others.extend(rule.run_by.iter().filter_map(|runner| match runner {
            Runner::Agent => None,
            Runner::Command(name) => Some(name.clone()),
        }));
        others.remove(&draft.command);

        let (kind, token) = match &rule.login {
            None => (LoginKind::None, None),
            Some(Login::KeyAgent) => (LoginKind::KeyAgent, None),
            Some(Login::Token(token)) => (LoginKind::Token, Some(token.clone())),
        };
        let address = token.as_ref().map(|token| host_of(&token.address));
        let address = address.unwrap_or_default().to_owned();
        let sites: Vec<&str> = rule.sites.iter().map(String::as_str).collect();
        let sites = sites.join(", ");
        let program = rule.program.clone().unwrap_or_default();
        let first = format!("The first {} on the machine's path", draft.command);
        let program = cx.new(|cx| {
            let program = InputState::new(window, cx).default_value(program);
            program.placeholder(first)
        });
        let mut form = Self {
            network,
            origin,
            draft,
            others,
            program,
            program_error: None,
            kind,
            address: cx.new(|cx| InputState::new(window, cx).default_value(address)),
            address_error: None,
            has_sites: !rule.sites.is_empty(),
            sites: cx.new(|cx| InputState::new(window, cx).default_value(sites)),
            sites_error: None,
            signed_in: Vec::new(),
            checks: 0,
            requests: Vec::new(),
            numbers: 0,
            rule,
            token,
        };
        let requests = form.token.iter().flat_map(|token| token.requests.clone());
        for request in requests.collect::<Vec<_>>() {
            form.add_request(request, window, cx);
        }

        form.check_login(cx);
        form
    }

    fn add_request(&mut self, request: RequestRule, window: &mut Window, cx: &mut Context<Self>) {
        self.numbers += 1;
        let path = shown_path(&request.path);
        self.requests.push(Request {
            number: self.numbers,
            method: request.method,
            path: cx.new(|cx| InputState::new(window, cx).default_value(path)),
            rule: request.rule,
            error: None,
        });
        cx.notify();
    }

    /// What is chosen now, whether or not it is complete.
    fn login(&self) -> Option<Login> {
        match self.kind {
            LoginKind::None => None,
            LoginKind::KeyAgent => Some(Login::KeyAgent),
            LoginKind::Token => self.token.clone().map(Login::Token),
        }
    }

    /// Asks each machine that is online whether it has the login.
    fn check_login(&mut self, cx: &mut Context<Self>) {
        self.checks += 1;
        self.signed_in.clear();
        cx.notify();
        let Some(login) = self.login() else {
            return;
        };

        let check = self.checks;
        let network = self.network.read(cx);
        for machine in network.machines().unwrap_or_default().to_vec() {
            let id = machine.machine;
            if !machine.is_online {
                self.signed_in.push((id, SignedIn::Unknown));
                continue;
            }

            let command = Command::CheckCommandLogin {
                machine: id.clone(),
                login: login.clone(),
            };
            let answer = self.network.read(cx).request(command);
            self.signed_in.push((id.clone(), SignedIn::Checking));
            cx.spawn(async move |this, cx| {
                let signed_in = match answer.await {
                    Ok(_) => SignedIn::Yes,
                    Err(RequestError::Refused(error))
                        if error.reason == ErrorReason::Unavailable =>
                    {
                        SignedIn::No(error.message.into())
                    }
                    Err(_) => SignedIn::Unknown,
                };
                let _ = this.update(cx, |this, cx| {
                    if this.checks != check {
                        return;
                    }

                    let mut states = this.signed_in.iter_mut();
                    if let Some((_, state)) = states.find(|(known, _)| *known == id) {
                        *state = signed_in;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        let mut rule = self.rule.clone();
        let program = self.program.read(cx).value().trim().to_owned();
        let is_whole = program.is_empty() || program.starts_with('/');
        self.program_error = (!is_whole).then(|| {
            let example = format!("/usr/bin/{}", self.draft.command);
            format!("Enter the full path of the program, like {example}").into()
        });
        rule.program = (!program.is_empty()).then_some(program);
        let sites = self.sites.read(cx).value();
        let sites = sites.split([',', ' ']).filter(|site| !site.is_empty());
        rule.sites = sites.map(str::to_owned).collect();
        self.sites_error = rule.sites.iter().find_map(|site| {
            check_site(site).map(|_| SharedString::from(format!("{site} is not a site. Enter sites like example.com or *.example.com, with commas between them")))
        });

        self.address_error = None;
        let mut requests = Vec::new();
        if self.kind == LoginKind::Token {
            let address = self.address.read(cx).value().trim().to_owned();
            let wrong = address.contains('*') || check_site(name_of(&address)).is_some();
            self.address_error =
                wrong.then(|| "Enter the name of one site, like api.example.com".into());
            for request in &mut self.requests {
                let path = request.path.read(cx).value().trim().to_owned();
                request.error = path
                    .is_empty()
                    .then(|| format!("Enter an address like example/site, or {EVERYTHING}").into());
                requests.push(RequestRule {
                    method: request.method.clone(),
                    path: stored_path(&path),
                    rule: request.rule,
                });
            }

            if let Some(token) = &mut self.token {
                token.requests = requests;
                if host_of(&token.address) != address {
                    token.address = format!("https://{address}");
                }
            }
        }

        let is_request_wrong = self.requests.iter().any(|request| request.error.is_some());
        let is_token = self.kind == LoginKind::Token;
        let is_wrong = self.program_error.is_some()
            || self.sites_error.is_some()
            || self.address_error.is_some()
            || (is_token && is_request_wrong);
        if is_wrong {
            cx.notify();
            return;
        }

        rule.login = self.login();
        let draft = self.draft.clone();
        let edit = Rc::new(move |network: &Network| with_command(network, &draft, &rule));
        let view = cx.entity();
        let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
        Origin::save(&self.origin, edit, show, window, cx);
    }

    /// The policies that have this set of rules.
    fn users(&self, cx: &App) -> Vec<(PolicyId, Policy)> {
        let policies = self.network.read(cx).policies().into_iter();
        let users = policies.filter(|(_, policy)| policy.command_sets.contains(&self.draft.id));
        users.collect()
    }

    fn delete(&self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        let command = self.draft.command.clone();
        let id = self.draft.id;
        let users = self.users(cx).into_iter().map(|(_, policy)| policy.name);
        let users: Vec<String> = users.collect();
        let consequence = format!(
            "{command} will have no rules of its own in: {}. This cannot be undone.",
            users.join(", ")
        );
        let network = self.network.clone();
        window.close_dialog(cx);
        window.defer(cx, move |window, cx| {
            let name = command.clone();
            confirm_delete(&name, consequence, window, cx, move |cx| {
                let command = command.clone();
                network.update(cx, |network, cx| {
                    network.save(move |network| without_command(network, id, &command), cx);
                });
            });
        });
    }

    /// Says which other policies change too.
    fn shared_with(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let users = self.users(cx).into_iter();
        let others = users.filter(|(id, _)| *id != self.draft.policy);
        let others: Vec<String> = others.map(|(_, policy)| policy.name).collect();
        let what = match others.len() {
            0 => return None,
            1 => "the policy",
            _ => "the policies",
        };
        let names = all_of(&others);
        let text = format!("These rules are shared. Saving also changes {what} {names}.");
        let content = div().child(text.clone());
        Some(spoken(content, "shared-rules", Role::Note, text))
    }

    fn runners(&self, cx: &mut Context<Self>) -> Div {
        let agent = [(Runner::Agent, SharedString::from("The agent"))];
        let others = self.others.iter();
        let others = others.map(|name| (Runner::Command(name.clone()), name.clone().into()));
        let boxes = agent.into_iter().chain(others).map(|(runner, name)| {
            let is_command = runner != Runner::Agent;
            let checkbox = Checkbox::new(ElementId::Name(format!("run-by-{name}").into()))
                .label(name)
                .checked(self.rule.run_by.contains(&runner))
                .on_change(cx.listener(move |this, may: &bool, _, cx| {
                    if *may {
                        this.rule.run_by.insert(runner.clone());
                    } else {
                        this.rule.run_by.remove(&runner);
                    }

                    cx.notify();
                }));
            if is_command {
                checkbox
                    .font_family(theme::code_font(cx))
                    .font_weight(FontWeight::SEMIBOLD)
            } else {
                checkbox
            }
        });
        let boxes = div().h_flex().flex_wrap().gap(px(22.)).children(boxes);
        field("Can be run by", boxes, cx)
    }

    fn login_select(&self, cx: &mut Context<Self>) -> Div {
        let own = SharedString::from(format!("{}'s own login", self.draft.command));
        let mut options = vec![("No login".into(), LoginKind::None)];
        if self.token.is_some() {
            options.push((own, LoginKind::Token));
        }

        options.push(("SSH keys".into(), LoginKind::KeyAgent));
        let shown = options.iter().find(|(_, kind)| *kind == self.kind);
        let shown = shown.map_or_else(SharedString::default, |(name, _)| name.clone());
        let form = cx.entity();
        let kind = self.kind;
        let options = options
            .into_iter()
            .map(|(name, login)| (name, login, login == kind))
            .collect();
        let login = pick(
            select("login", "Login", None, shown, cx),
            options,
            move |kind, _, cx| {
                form.update(cx, |form, cx| {
                    form.kind = kind;
                    form.has_sites |= !form.sites.read(cx).value().trim().is_empty();
                    form.check_login(cx);
                    cx.notify();
                });
            },
        );
        field("Login", login, cx).flex_1().min_w_0()
    }

    fn signed_in_on(&self, cx: &App) -> Option<Div> {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let known = self.signed_in.iter().filter_map(|(machine, state)| {
            let name = network.machine_name(machine)?;
            Some((name.to_owned(), state))
        });
        let known: Vec<(String, &SignedIn)> = known.collect();
        if known.is_empty() {
            return None;
        }

        let states = known.iter().enumerate().map(|(at, (machine, state))| {
            let (picture, colour, text) = match state {
                SignedIn::Yes => (Some(icons::CHECK), colours.good, machine.clone()),
                SignedIn::No(_) => (
                    Some(icons::WARNING),
                    colours.bad,
                    format!("{machine}: not signed in"),
                ),
                SignedIn::Checking => (None, colours.muted, format!("{machine}: checking")),
                SignedIn::Unknown => (None, colours.muted, format!("{machine}: not checked")),
            };
            let (label, text_colour) = match state {
                SignedIn::Yes => (format!("{machine}: signed in"), colours.text),
                _ => (text.clone(), colour),
            };
            let picture = picture.map(|picture| icon(picture).size_4().text_color(colour));
            div()
                .id(("signed-in-on", at))
                .test_support()
                .role(Role::Status)
                .aria_label(SharedString::from(label))
                .h_flex()
                .gap(px(6.))
                .text_color(text_colour)
                .children(picture)
                .child(text)
        });
        let states = div().h_flex().flex_wrap().gap(px(20.)).children(states);

        let sign_in = self.sign_in_command(cx);
        let mut to_do: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (machine, state) in &known {
            if let SignedIn::No(help) = state {
                let what = sign_in.clone().unwrap_or_else(|| help.to_string());
                to_do.entry(what).or_default().push(machine.clone());
            }
        }

        let to_do = to_do.into_iter().enumerate();
        let to_do = to_do.map(|(at, (what, machines))| {
            let machines = all_of(&machines);
            if sign_in.is_some() {
                let name = format!("the command to run on {machines}");
                let label = format!("Run on {machines} to sign in");
                return field(label, code(name, what, cx), cx);
            }

            let help = div().child(what.clone());
            let help = spoken(help, ("sign-in-help", at), Role::Note, what);
            field(format!("On {machines}"), help, cx)
        });
        let content = div().v_flex().gap(px(5.)).child(states).children(to_do);
        Some(field("Signed in on", content, cx))
    }

    /// For the tools whose own sign-in this app knows.
    fn sign_in_command(&self, cx: &App) -> Option<String> {
        let token = self.token.as_ref();
        let token = token.filter(|_| self.kind == LoginKind::Token)?;
        let LoginSource::Command(line) = &token.source else {
            return None;
        };
        let site = self.address.read(cx).value().trim().to_owned();
        command_line_tools::sign_in_command(line, &site)
    }

    fn change_request(&mut self, number: usize, change: impl FnOnce(&mut Request)) {
        let mut requests = self.requests.iter_mut();
        if let Some(request) = requests.find(|request| request.number == number) {
            change(request);
        }
    }

    fn request_row(&self, at: usize, request: &Request, cx: &mut Context<Self>) -> Div {
        let number = request.number;
        let path = request.path.read(cx).value();
        let form = cx.entity();
        let mut methods: Vec<(SharedString, String)> = METHODS
            .map(|(name, method)| (name.into(), method.to_owned()))
            .into();
        if !methods.iter().any(|(_, method)| *method == request.method) {
            methods.push((request.method.clone().into(), request.method.clone()));
        }

        let mut names = methods.iter();
        let name = names.find(|(_, method)| *method == request.method);
        let name = name.map_or_else(SharedString::default, |(name, _)| name.clone());
        let method = pick(
            select(
                ("method", number),
                format!("Action on {path}"),
                None,
                name.clone(),
                cx,
            ),
            methods
                .into_iter()
                .map(|(name, method)| {
                    let is_chosen = method == request.method;
                    (name, method, is_chosen)
                })
                .collect(),
            {
                let form = form.clone();
                move |method, _, cx| {
                    form.update(cx, |form, cx| {
                        form.change_request(number, |request| request.method = method);
                        cx.notify();
                    });
                }
            },
        );
        let rule = rule_select(
            format!("request-{number}"),
            format!("{name} {path}"),
            request.rule,
            true,
            cx,
            move |rule, _, cx| {
                form.update(cx, |form, cx| {
                    form.change_request(number, |request| request.rule = rule);
                    cx.notify();
                });
            },
        );
        let remove = small_icon_button(
            ("remove-request", number),
            icons::CLOSE,
            format!("Remove {name} {path}"),
            cx,
        )
        .on_click(cx.listener(move |form, _, _, cx| {
            form.requests.retain(|request| request.number != number);
            cx.notify();
        }));
        let label = numbered("Address", at, self.requests.len());
        let error = request.error.clone();
        let is_wrong = error.is_some();
        div()
            .v_flex()
            .gap_1()
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        div()
                            .w(ui_appearance::text(px(100.), cx))
                            .flex_none()
                            .child(method),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(TextBox::new(label, &request.path).wrong(is_wrong)),
                    )
                    .child(
                        div()
                            .w(ui_appearance::text(px(140.), cx))
                            .flex_none()
                            .child(rule),
                    )
                    .child(div().w(px(30.)).flex_none().child(remove)),
            )
            .children(error.map(|error| problem("request", error, cx)))
    }

    fn requests(&self, cx: &mut Context<Self>) -> Option<Div> {
        let token = self.token.as_ref();
        let token = token.filter(|_| self.kind == LoginKind::Token)?;
        let requests = self.requests.iter().enumerate();
        let rows: Vec<Div> = requests
            .map(|(at, request)| self.request_row(at, request, cx))
            .collect();
        let form = cx.entity();
        let other = rule_select(
            "other-requests".to_owned(),
            "Everything else".to_owned(),
            token.other_requests,
            true,
            cx,
            move |rule, _, cx| {
                form.update(cx, |form, cx| {
                    if let Some(token) = &mut form.token {
                        token.other_requests = rule;
                    }

                    cx.notify();
                });
            },
        );
        let other = div()
            .h_flex()
            .gap_2()
            .child(div().flex_1().pl(px(10.)).child("Everything else"))
            .child(
                div()
                    .w(ui_appearance::text(px(140.), cx))
                    .flex_none()
                    .child(other),
            )
            .child(div().w(px(30.)).flex_none());
        let add = quiet_button("add-request", "Add", cx)
            .icon(icon(icons::ADD))
            .on_click(cx.listener(|form, _, window, cx| {
                let request = RequestRule {
                    method: "GET".to_owned(),
                    path: String::new(),
                    rule: Rule::Ask,
                };
                form.add_request(request, window, cx);
                if let Some(request) = form.requests.last() {
                    let path = request.path.clone();
                    path.update(cx, |path, cx| path.focus(window, cx));
                }
            }));
        let list = div()
            .v_flex()
            .gap(px(13.))
            .children(rows)
            .child(other)
            .child(div().h_flex().child(add));
        Some(field("What it can do with this login", list, cx))
    }

    fn files(&self, cx: &mut Context<Self>) -> Div {
        let form = cx.entity();
        let chosen = self.rule.chat_folder;
        let shown = FILES.iter().find(|(_, folder)| *folder == chosen);
        let shown = shown.map_or("None", |(name, _)| name);
        let options = FILES.map(|(name, folder)| (name.into(), folder, folder == chosen));
        let files = pick(
            select("files", "Files it can see", None, shown, cx),
            options.into(),
            move |folder, _, cx| {
                form.update(cx, |form, cx| {
                    form.rule.chat_folder = folder;
                    cx.notify();
                });
            },
        );
        field("Files it can see", files, cx)
    }

    fn folders(&self, cx: &mut Context<Self>) -> Div {
        let edit = icon_button(
            "edit-command-folders",
            icons::EDIT,
            "Edit extra folders",
            cx,
        );
        let edit = edit.on_click(cx.listener(|this, _, window, cx| {
            let form = cx.entity();
            let save = move |folders, _: Option<()>, cx: &mut App| {
                form.update(cx, |form, cx| {
                    form.rule.folders = whole_paths(folders);
                    cx.notify();
                });
            };
            let keep = Keep::InForm(Rc::new(save));
            edit_folders(&this.network, &this.rule.folders, window, cx, keep);
        }));
        listed("Extra folders", folders_name(&self.rule.folders), edit, cx)
    }

    fn variables(&self, cx: &mut Context<Self>) -> Div {
        let edit = icon_button(
            "edit-command-variables",
            icons::EDIT,
            "Edit environment variables",
            cx,
        );
        let edit = edit.on_click(cx.listener(|this, _, window, cx| {
            let form = cx.entity();
            let names = this.rule.environment.iter();
            let names = names.map(|name| (name.clone(), ())).collect();
            let save = move |names: BTreeMap<String, ()>, _: Option<()>, cx: &mut App| {
                form.update(cx, |form, cx| {
                    form.rule.environment = names.into_keys().collect();
                    cx.notify();
                });
            };
            let keep = Keep::InForm(Rc::new(save));
            EntriesForm::open(&VARIABLES, &names, None, window, cx, keep);
        }));
        let count = match self.rule.environment.len() {
            0 => "None".to_owned(),
            1 => "1 variable".to_owned(),
            count => format!("{count} variables"),
        };
        listed("Environment variables", count, edit, cx)
    }
}

impl Render for CommandForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_token = self.kind == LoginKind::Token;
        let sites = text_field(
            "Sites it can reach",
            &self.sites,
            self.sites_error.as_ref(),
            cx,
        );
        let sites = sites.flex_1().min_w_0();
        let (beside, below) = if is_token {
            let address = text_field(
                "Sent only to",
                &self.address,
                self.address_error.as_ref(),
                cx,
            );
            let below = self.has_sites.then_some(sites);
            (address.flex_1().min_w_0(), below)
        } else {
            (sites, None)
        };
        let error = self.program_error.clone();
        let program = TextBox::new("Program", &self.program)
            .wrong(error.is_some())
            .code();
        let program = field("Program", program, cx)
            .children(error.map(|error| problem("program", error, cx)));
        let third = |content: Div| content.flex_1().min_w_0();
        let sets = self.network.read(cx).command_sets();
        let mut sets = sets.iter();
        let is_saved = sets.any(|(id, set)| {
            *id == self.draft.id && set.commands.contains_key(&self.draft.command)
        });
        let name = self.draft.command.clone();
        let delete = is_saved.then(|| {
            quiet_button("delete-command", "Delete", cx)
                .accessibility_label(format!("Delete the rules for {name}"))
                .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx)))
        });
        let save = main_button("save", "Save", cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(
                div()
                    .id("command")
                    .test_support()
                    .v_flex()
                    .gap(px(14.))
                    .max_h((window.viewport_size().height - AROUND).max(px(200.)))
                    .overflow_y_scroll()
                    .children(self.shared_with(cx))
                    .child(program)
                    .child(self.runners(cx))
                    .child(
                        div()
                            .h_flex()
                            .items_start()
                            .gap_3()
                            .child(self.login_select(cx))
                            .child(beside),
                    )
                    .children(below)
                    .children(self.signed_in_on(cx))
                    .children(self.requests(cx))
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .child(third(self.files(cx)))
                            .child(third(self.folders(cx)))
                            .child(third(self.variables(cx))),
                    ),
            )
            .children(self.origin.read(cx).problem(cx))
            .child(
                footer()
                    .mt(px(2.))
                    .children(delete)
                    .child(div().flex_1())
                    .child(
                        quiet_button("cancel", "Cancel", cx)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(self.origin.read(cx).button(save, cx)),
            )
    }
}

/// How much is in a list, with the way to edit it.
fn listed(label: &'static str, count: String, edit: Button, cx: &App) -> Div {
    let name = format!("{label}: {count}");
    let count = spoken(div().child(count), label, Role::Group, name);
    let line = div()
        .h_flex()
        .min_h(ui_appearance::row(px(32.), cx))
        .gap_1()
        .pl(px(10.))
        .child(div().flex_1().min_w_0().child(count))
        .child(edit);
    field(label, line, cx)
}

/// The name at an address, without its port.
fn name_of(address: &str) -> &str {
    let port = address.rsplit_once(':');
    let port = port.filter(|(_, port)| port.parse::<u16>().is_ok());
    port.map_or(address, |(name, _)| name)
}

fn shown_path(path: &str) -> String {
    match path {
        "/**" => EVERYTHING.to_owned(),
        path => path.strip_prefix('/').unwrap_or(path).to_owned(),
    }
}

fn stored_path(path: &str) -> String {
    if path.eq_ignore_ascii_case(EVERYTHING) {
        return "/**".to_owned();
    }

    format!("/{}", path.strip_prefix('/').unwrap_or(path))
}
