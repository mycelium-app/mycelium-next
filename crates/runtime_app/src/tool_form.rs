//! Adds a tool, or gives one another access token.

use std::collections::BTreeSet;

use gpui_kit::{
    component::{StyledExt, WindowExt, input::InputState},
    *,
};
use runtime_protocol::{
    bao::{self, BaoRules, BaoTool},
    client::RequestError,
    command::{Command, ErrorReason, Reply, SecretChange},
    git::{self, CheckedToken, Forge, GitRules, GitTool, GitTools, LONGEST_TOOL_NAME},
    id::{BaoToolId, GitToolId},
    mcp::Secret,
};
use ui_appearance::{
    TextBox, busy, dialog_footer, field, main_button, pick, problem, quiet_button, select,
    text_field,
};

use crate::{
    accounts::check_taken,
    icons::{self, icon},
    network::{
        Network, Tool, ToolId, bao_tools_id, changing_git_tool, forge_name, git_tool_names_id,
        git_tools_id, set,
    },
    storage_form::typed,
    tool_access::{ToolRules, set_rules},
    tool_rules::RulesOfNew,
    tools::{Shown, ToolsPage},
    widgets::{DialogTitle, is_closing},
};

/// What an error is about.
enum Wrong {
    Name(SharedString),
    Address(SharedString),
    Token(SharedString),
    /// Nothing that was typed, such as a server that does not answer.
    Whole(SharedString),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Forge(Forge),
    Bao,
}

impl Kind {
    const ALL: [Self; 3] = [
        Self::Forge(Forge::GitLab),
        Self::Forge(Forge::GitHub),
        Self::Bao,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Forge(forge) => forge_name(forge),
            Self::Bao => "OpenBao",
        }
    }

    /// Empty if everybody has a server of their own.
    fn public_address(self) -> &'static str {
        match self {
            Self::Forge(Forge::GitLab) => "https://gitlab.com",
            Self::Forge(Forge::GitHub) => "https://github.com",
            Self::Bao => "",
        }
    }

    fn example(self) -> &'static str {
        match self {
            Self::Forge(_) => "https://git.example.com",
            Self::Bao => "https://bao.example.com",
        }
    }

    fn new_tool(self) -> Server {
        match self {
            Self::Forge(forge) => Server::Git(GitToolId::generate(), forge),
            Self::Bao => Server::Bao(BaoToolId::generate()),
        }
    }
}

/// The tool that the dialog is about.
#[derive(Clone, Copy)]
enum Server {
    Git(GitToolId, Forge),
    Bao(BaoToolId),
}

impl Server {
    fn id(self) -> ToolId {
        match self {
            Self::Git(id, _) => ToolId::Git(id),
            Self::Bao(id) => ToolId::Bao(id),
        }
    }

    fn kind(self) -> Kind {
        match self {
            Self::Git(_, forge) => Kind::Forge(forge),
            Self::Bao(_) => Kind::Bao,
        }
    }
}

/// What a server said about a token that it takes.
enum Checked {
    Git(GitToolId, Forge, CheckedToken),
    Bao(BaoToolId, bao::CheckedToken),
}

pub struct ToolForm {
    page: Entity<ToolsPage>,
    network: Entity<Network>,
    server: Server,
    is_new: bool,
    name: Entity<InputState>,
    /// What the name is until the person types one.
    offered_name: String,
    address: Entity<InputState>,
    token: Entity<InputState>,
    rules: Entity<RulesOfNew>,
    wrong: Vec<Wrong>,
    /// Ends when the dialog is closed.
    saving: Option<Task<()>>,
}

impl ToolForm {
    pub fn add(
        page: Entity<ToolsPage>,
        network: Entity<Network>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let kind = Kind::ALL[0];
        let address = kind.public_address().to_owned();
        let tool = (kind.new_tool(), address);
        Self::open(page, network, tool, true, window, cx);
    }

    pub fn replace_token(
        page: Entity<ToolsPage>,
        network: Entity<Network>,
        tool: &Tool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let tool = match tool {
            Tool::Git(id, tool) => (Server::Git(*id, tool.forge), tool.address.clone()),
            Tool::Bao(id, tool) => (Server::Bao(*id), tool.address.clone()),
        };
        Self::open(page, network, tool, false, window, cx);
    }

    fn open(
        page: Entity<ToolsPage>,
        network: Entity<Network>,
        (server, address): (Server, String),
        is_new: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let rules = RulesOfNew::new(network.clone(), "", cx);
        let offered_name = free_name(
            server.kind(),
            &names_of_others(network.read(cx), server.id()),
        );
        let view = cx.new(|cx| Self {
            page,
            network,
            server,
            is_new,
            name: cx.new(|cx| InputState::new(window, cx).default_value(offered_name.clone())),
            offered_name,
            address: cx.new(|cx| InputState::new(window, cx).default_value(address)),
            token: cx.new(|cx| InputState::new(window, cx).masked(true)),
            rules,
            wrong: Vec::new(),
            saving: None,
        });
        let title = if is_new {
            "Add a tool"
        } else {
            "Replace token"
        };
        let submit = view.clone();
        DialogTitle::from(title).form().open(
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            window,
            cx,
        );
    }

    /// Takes the name and the public server of a kind, each unless another was typed.
    fn choose(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        let name = typed(&self.name, cx);
        if name.is_empty() || name == self.offered_name {
            let others = names_of_others(self.network.read(cx), self.server.id());
            self.offered_name = free_name(kind, &others);
            let offered = self.offered_name.clone();
            self.name
                .update(cx, |field, cx| field.set_value(offered, window, cx));
        }

        let address = typed(&self.address, cx);
        if address.is_empty() || address == self.server.kind().public_address() {
            self.address.update(cx, |field, cx| {
                field.set_value(kind.public_address(), window, cx);
            });
        }

        self.server = kind.new_tool();
        self.wrong.clear();
        cx.notify();
    }

    fn checked_address(&self, cx: &App) -> Result<String, Wrong> {
        check_address(self.server.kind(), &typed(&self.address, cx))
    }

    fn open_token_page(&mut self, forge: Forge, cx: &mut Context<Self>) {
        self.wrong
            .retain(|wrong| !matches!(wrong, Wrong::Address(_)));
        match self.checked_address(cx) {
            Ok(address) => cx.open_url(&token_page(forge, &address)),
            Err(wrong) => self.wrong.push(wrong),
        }

        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving.is_some() || is_closing(window, cx) {
            return;
        }

        self.wrong.clear();
        cx.notify();
        let name = typed(&self.name, cx);
        if self.is_new {
            let others = names_of_others(self.network.read(cx), self.server.id());
            let wrong = check_name(&name, &others);
            self.wrong.extend(wrong.map(Wrong::Name));
        }

        let token = typed(&self.token, cx);
        if token.is_empty() {
            self.wrong
                .push(Wrong::Token("Enter an access token".into()));
        }

        let address = match self.checked_address(cx) {
            Ok(address) if self.wrong.is_empty() => address,
            Ok(_) => return,
            Err(wrong) => {
                self.wrong.push(wrong);
                return;
            }
        };
        let kept = self.keep_token(address.clone(), Secret::new(token), cx);
        self.saving = Some(cx.spawn_in(window, async move |this, cx| {
            let kept = kept.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = None;
                match kept {
                    Ok(checked) => this.finish(name, address, checked, window, cx),
                    Err(wrong) => this.wrong.push(wrong),
                }

                cx.notify();
            });
        }));
    }

    /// Has Runtime keep the token, if the server takes it.
    fn keep_token(
        &self,
        address: String,
        token: Secret,
        cx: &App,
    ) -> impl Future<Output = Result<Checked, Wrong>> + use<> {
        let connection = self.network.read(cx).connection().clone();
        let server = self.server;
        async move {
            let given = token.clone();
            let check = match server {
                Server::Git(_, forge) => Command::Git(git::Request::CheckToken {
                    forge,
                    address,
                    token: given,
                }),
                Server::Bao(_) => Command::Bao(bao::Request::CheckToken {
                    address,
                    token: given,
                }),
            };
            let checked = match (connection.request(check).await, server) {
                (Ok(Reply::Git(git::Reply::Checked(checked))), Server::Git(id, forge)) => {
                    Checked::Git(id, forge, checked)
                }
                (Ok(Reply::Bao(bao::Reply::Checked(checked))), Server::Bao(id)) => {
                    Checked::Bao(id, checked)
                }
                (Ok(_), _) => {
                    return Err(Wrong::Whole("The token was not checked. Try again".into()));
                }
                (Err(RequestError::Refused(error)), _)
                    if error.reason == ErrorReason::SignInNeeded =>
                {
                    let name = server.kind().name();
                    let error = format!("{name} refuses this token. Check it, or create another");
                    return Err(Wrong::Token(error.into()));
                }
                (Err(error), _) => return Err(Wrong::Whole(error.to_string().into())),
            };
            let token = Some(token);
            let keep = match server {
                Server::Git(tool, _) => SecretChange::GitTool { tool, token },
                Server::Bao(tool) => SecretChange::BaoTool { tool, token },
            };
            match connection.request(Command::SetSecret(keep)).await {
                Ok(_) => Ok(checked),
                Err(error) => Err(Wrong::Whole(error.to_string().into())),
            }
        }
    }

    fn finish(
        &mut self,
        name: String,
        address: String,
        checked: Checked,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if is_closing(window, cx) {
            return;
        }

        window.close_dialog(cx);
        let id = match &checked {
            Checked::Git(id, ..) => ToolId::Git(*id),
            Checked::Bao(id, _) => ToolId::Bao(*id),
        };
        let rules = self.rules.read(cx).chosen().clone();
        let is_new = self.is_new;
        self.network.update(cx, |network, cx| match checked {
            Checked::Git(id, forge, checked) => {
                let ssh_addresses = checked.ssh_addresses.clone();
                network.took_git_token(id, checked);
                if is_new {
                    let mut tool = GitTool {
                        forge,
                        address,
                        ssh_addresses,
                        rules: Default::default(),
                        no_group_rules: GitRules::DENY,
                    };
                    for (group, rule) in rules {
                        let (of_groups, of_no_group) = (&mut tool.rules, &mut tool.no_group_rules);
                        set_rules(of_groups, of_no_group, group, GitRules::everything(rule));
                    }

                    let add = move |network: &Network| {
                        let tools = network.setting::<GitTools>(&git_tools_id());
                        let mut tools = tools.unwrap_or_default();
                        tools.0.insert(id, tool.clone());
                        let mut names = network.git_tool_names();
                        names.0.retain(|known, _| tools.0.contains_key(known));
                        names.0.insert(id, name.clone());
                        Some(vec![
                            set(git_tools_id(), &tools),
                            set(git_tool_names_id(), &names),
                        ])
                    };
                    network.save(add, cx);
                } else if has_other_addresses(network, id, &ssh_addresses) {
                    let edit = changing_git_tool(id, move |tool| {
                        tool.ssh_addresses.clone_from(&ssh_addresses);
                    });
                    network.save(move |network| edit(network), cx);
                } else {
                    cx.notify();
                }
            }
            Checked::Bao(id, checked) => {
                network.took_bao_token(id, checked);
                if !is_new {
                    cx.notify();
                    return;
                }

                let mut tool = BaoTool {
                    name,
                    address,
                    rules: Default::default(),
                    no_group_rules: BaoRules::DENY,
                };
                for (group, rule) in rules {
                    let (of_groups, of_no_group) = (&mut tool.rules, &mut tool.no_group_rules);
                    set_rules(of_groups, of_no_group, group, BaoRules::everything(rule));
                }

                let add = move |network: &Network| {
                    let mut tools = network.bao_tools();
                    tools.0.insert(id, tool.clone());
                    Some(vec![set(bao_tools_id(), &tools)])
                };
                network.save(add, cx);
            }
        });
        self.page
            .update(cx, |page, cx| page.show(Shown::Tool(id), cx));
    }

    fn token_field(&self, error: Option<&SharedString>, cx: &mut Context<Self>) -> Div {
        let label = "Access token";
        let create = match self.server {
            Server::Git(_, forge) => {
                let create = format!("Create one on {}", forge_name(forge));
                let create = quiet_button("create-token", create, cx).icon(icon(icons::OPEN));
                let open = cx.listener(move |this, _, _, cx| this.open_token_page(forge, cx));
                Some(create.flex_none().on_click(open))
            }
            Server::Bao(_) => None,
        };
        let token = TextBox::new(label, &self.token).wrong(error.is_some());
        let control = div()
            .h_flex()
            .flex_wrap()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(ui_appearance::text(px(160.), cx))
                    .child(token),
            )
            .children(create);
        let error = error.map(|error| problem(label, error.clone(), cx));
        field(label, control, cx).children(error)
    }
}

impl Render for ToolForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (mut name_error, mut address_error) = (None, None);
        let (mut token_error, mut failure) = (None, None);
        for wrong in &self.wrong {
            match wrong {
                Wrong::Name(error) => name_error = Some(error),
                Wrong::Address(error) => address_error = Some(error),
                Wrong::Token(error) => token_error = Some(error),
                Wrong::Whole(error) => failure = Some(error),
            }
        }

        let place = self.is_new.then(|| {
            let chosen = self.server.kind();
            let kind = select("kind", "Tool", None, chosen.name(), cx);
            let options = Kind::ALL.map(|it| (it.name().into(), it, it == chosen));
            let form = cx.entity();
            let kind = pick(kind, options.to_vec(), move |kind, window, cx| {
                form.update(cx, |form, cx| form.choose(kind, window, cx));
            });
            let name = text_field("Name", &self.name, name_error, cx);
            let address = text_field("Address", &self.address, address_error, cx);
            [field("Tool", kind, cx), name, address]
        });
        let token = self.token_field(token_error, cx);
        let rules = self
            .is_new
            .then(|| field("For each group", self.rules.clone(), cx));
        let action = if self.is_new { "Add" } else { "Save" };
        let save = busy(main_button("save", action, cx), self.saving.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .children(place.into_iter().flatten())
            .child(token)
            .children(rules)
            .children(failure.map(|failure| problem("tool", failure.clone(), cx)))
            .child(dialog_footer(save, cx))
    }
}

/// What the other tools are called. One without a name counts with what is shown for it.
pub fn names_of_others(network: &Network, id: ToolId) -> Vec<String> {
    let mut names = network.git_tool_names().0;
    let tools = network.tools().into_iter();
    let others = tools.filter(|(_, tool)| tool.id() != id);
    let others = others.map(|(shown, tool)| match tool {
        Tool::Git(other, _) => names.remove(&other).unwrap_or(shown),
        Tool::Bao(..) => shown,
    });
    others.collect()
}

/// "GitHub", or "GitHub 2" if another tool is called that.
fn free_name(kind: Kind, others: &[String]) -> String {
    let name = kind.name();
    let mut number = 1;
    let mut free = name.to_owned();
    while check_taken(&free, "tool", others.iter()).is_some() {
        number += 1;
        free = format!("{name} {number}");
    }

    free
}

/// What is wrong with a name for a tool.
pub fn check_name(name: &str, others: &[String]) -> Option<SharedString> {
    if name.is_empty() {
        return Some("Enter a name".into());
    }

    if name.chars().count() > LONGEST_TOOL_NAME {
        return Some(format!("Enter a name of at most {LONGEST_TOOL_NAME} characters").into());
    }

    check_taken(name, "tool", others.iter())
}

fn has_other_addresses(network: &Network, id: GitToolId, addresses: &BTreeSet<String>) -> bool {
    let tool = network.tool(ToolId::Git(id));
    tool.is_some_and(
        |(_, tool)| matches!(tool, Tool::Git(_, tool) if tool.ssh_addresses != *addresses),
    )
}

/// The address of a server, as it is saved.
fn check_address(kind: Kind, typed: &str) -> Result<String, Wrong> {
    let address = typed.trim_end_matches('/').to_lowercase();
    let Some(host) = address.strip_prefix("https://") else {
        let error = "Enter an address that starts with https://";
        return Err(Wrong::Address(error.into()));
    };
    let is_other = |it: char| it.is_whitespace() || "/\\?#@%\"'<>".contains(it);
    if host.is_empty() || host.contains(is_other) {
        let example = kind.example();
        let error = format!("Enter only the address of the server, such as {example}");
        return Err(Wrong::Address(error.into()));
    }

    Ok(address)
}

/// Where a person creates a token, with what it needs already chosen.
fn token_page(forge: Forge, address: &str) -> String {
    match forge {
        Forge::GitLab => format!(
            "{address}/-/user_settings/personal_access_tokens?name=Mycelium%20Runtime&description=Git%20for%20the%20chats%20of%20Mycelium%20Runtime&scopes=write_repository,read_api"
        ),
        Forge::GitHub => format!(
            "{address}/settings/tokens/new?description=Mycelium%20Runtime&scopes=repo,workflow"
        ),
    }
}
