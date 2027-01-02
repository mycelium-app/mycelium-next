//! Adds a Git server, or gives one another access token.

use std::collections::BTreeSet;

use gpui_kit::{
    component::{StyledExt, WindowExt, input::InputState},
    *,
};
use runtime_protocol::{
    client::RequestError,
    command::{Command, ErrorReason, Reply, SecretChange},
    git::{self, CheckedToken, Forge, GitRules, GitTool, GitTools, LONGEST_TOOL_NAME},
    id::GitToolId,
    mcp::Secret,
};
use ui_appearance::{
    TextBox, busy, dialog_footer, field, main_button, pick, problem, quiet_button, select,
    text_field,
};

use crate::{
    accounts::check_taken,
    git_rules::{everything, set_rules},
    icons::{self, icon},
    network::{Network, changing_git_tool, forge_name, git_tool_names_id, git_tools_id, set},
    storage_form::typed,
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

pub struct ToolForm {
    page: Entity<ToolsPage>,
    network: Entity<Network>,
    id: GitToolId,
    is_new: bool,
    forge: Forge,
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
        let forge = Forge::GitLab;
        let address = public_address(forge).to_owned();
        let tool = (GitToolId::generate(), forge, address);
        Self::open(page, network, tool, true, window, cx);
    }

    pub fn replace_token(
        page: Entity<ToolsPage>,
        network: Entity<Network>,
        (id, tool): (GitToolId, &GitTool),
        window: &mut Window,
        cx: &mut App,
    ) {
        let tool = (id, tool.forge, tool.address.clone());
        Self::open(page, network, tool, false, window, cx);
    }

    fn open(
        page: Entity<ToolsPage>,
        network: Entity<Network>,
        (id, forge, address): (GitToolId, Forge, String),
        is_new: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let rules = RulesOfNew::new(network.clone(), "", cx);
        let offered_name = free_name(forge, &names_of_others(network.read(cx), id));
        let view = cx.new(|cx| Self {
            page,
            network,
            id,
            is_new,
            forge,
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

    /// Takes the name and the public server of a forge, each unless another was typed.
    fn choose(&mut self, forge: Forge, window: &mut Window, cx: &mut Context<Self>) {
        let name = typed(&self.name, cx);
        if name.is_empty() || name == self.offered_name {
            let others = names_of_others(self.network.read(cx), self.id);
            self.offered_name = free_name(forge, &others);
            let offered = self.offered_name.clone();
            self.name
                .update(cx, |field, cx| field.set_value(offered, window, cx));
        }

        let address = typed(&self.address, cx);
        if address.is_empty() || address == public_address(self.forge) {
            self.address.update(cx, |field, cx| {
                field.set_value(public_address(forge), window, cx);
            });
        }

        self.forge = forge;
        self.wrong.clear();
        cx.notify();
    }

    fn checked_address(&self, cx: &App) -> Result<String, Wrong> {
        check_address(&typed(&self.address, cx))
    }

    fn open_token_page(&mut self, cx: &mut Context<Self>) {
        self.wrong
            .retain(|wrong| !matches!(wrong, Wrong::Address(_)));
        match self.checked_address(cx) {
            Ok(address) => cx.open_url(&token_page(self.forge, &address)),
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
            let others = names_of_others(self.network.read(cx), self.id);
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
    ) -> impl Future<Output = Result<CheckedToken, Wrong>> + use<> {
        let connection = self.network.read(cx).connection().clone();
        let (tool, forge) = (self.id, self.forge);
        async move {
            let check = Command::Git(git::Request::CheckToken {
                forge,
                address,
                token: token.clone(),
            });
            let checked = match connection.request(check).await {
                Ok(Reply::Git(git::Reply::Checked(checked))) => checked,
                Ok(_) => return Err(Wrong::Whole("The token was not checked. Try again".into())),
                Err(RequestError::Refused(error)) if error.reason == ErrorReason::SignInNeeded => {
                    let name = forge_name(forge);
                    let error = format!("{name} refuses this token. Check it, or create another");
                    return Err(Wrong::Token(error.into()));
                }
                Err(error) => return Err(Wrong::Whole(error.to_string().into())),
            };
            let token = Some(token);
            let keep = Command::SetSecret(SecretChange::GitTool { tool, token });
            match connection.request(keep).await {
                Ok(_) => Ok(checked),
                Err(error) => Err(Wrong::Whole(error.to_string().into())),
            }
        }
    }

    fn finish(
        &mut self,
        name: String,
        address: String,
        checked: CheckedToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if is_closing(window, cx) {
            return;
        }

        window.close_dialog(cx);
        let id = self.id;
        let ssh_addresses = checked.ssh_addresses.clone();
        let new = self.is_new.then(|| self.new_tool(address, &checked, cx));
        self.network.update(cx, |network, cx| {
            network.took_git_token(id, checked);
            match new {
                Some(new) => network.save(
                    move |network| {
                        let tools = network.setting::<GitTools>(&git_tools_id());
                        let mut tools = tools.unwrap_or_default();
                        tools.0.insert(id, new.clone());
                        let mut names = network.git_tool_names();
                        names.0.retain(|known, _| tools.0.contains_key(known));
                        names.0.insert(id, name.clone());
                        Some(vec![
                            set(git_tools_id(), &tools),
                            set(git_tool_names_id(), &names),
                        ])
                    },
                    cx,
                ),
                None if has_other_addresses(network, id, &ssh_addresses) => {
                    let edit = changing_git_tool(id, move |tool| {
                        tool.ssh_addresses.clone_from(&ssh_addresses);
                    });
                    network.save(move |network| edit(network), cx);
                }
                None => cx.notify(),
            }
        });
        self.page
            .update(cx, |page, cx| page.show(Shown::Tool(id), cx));
    }

    fn new_tool(&self, address: String, checked: &CheckedToken, cx: &App) -> GitTool {
        let mut tool = GitTool {
            forge: self.forge,
            address,
            ssh_addresses: checked.ssh_addresses.clone(),
            rules: Default::default(),
            no_group_rules: GitRules::DENY,
        };
        for (group, rule) in self.rules.read(cx).chosen() {
            set_rules(&mut tool, *group, everything(*rule));
        }

        tool
    }

    fn token_field(&self, error: Option<&SharedString>, cx: &mut Context<Self>) -> Div {
        let label = "Access token";
        let create = format!("Create one on {}", forge_name(self.forge));
        let create = quiet_button("create-token", create, cx)
            .icon(icon(icons::OPEN))
            .on_click(cx.listener(|this, _, _, cx| this.open_token_page(cx)));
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
            .child(create.flex_none());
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
            let forge = select("forge", "Tool", None, forge_name(self.forge), cx);
            let options = [Forge::GitLab, Forge::GitHub];
            let options = options.map(|it| (forge_name(it).into(), it, it == self.forge));
            let form = cx.entity();
            let forge = pick(forge, options.to_vec(), move |forge, window, cx| {
                form.update(cx, |form, cx| form.choose(forge, window, cx));
            });
            let name = text_field("Name", &self.name, name_error, cx);
            let address = text_field("Address", &self.address, address_error, cx);
            [field("Tool", forge, cx), name, address]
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
pub fn names_of_others(network: &Network, id: GitToolId) -> Vec<String> {
    let mut names = network.git_tool_names().0;
    let others = network
        .git_tools()
        .into_iter()
        .filter(|(other, ..)| *other != id);
    others
        .map(|(other, shown, _)| names.remove(&other).unwrap_or(shown))
        .collect()
}

/// "GitHub", or "GitHub 2" if another tool is called that.
fn free_name(forge: Forge, others: &[String]) -> String {
    let name = forge_name(forge);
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
    let tools = network.git_tools();
    let mut tools = tools.iter().filter(|(known, ..)| *known == id);
    tools.any(|(.., tool)| tool.ssh_addresses != *addresses)
}

fn public_address(forge: Forge) -> &'static str {
    match forge {
        Forge::GitLab => "https://gitlab.com",
        Forge::GitHub => "https://github.com",
    }
}

/// The address of a server, as it is saved.
fn check_address(typed: &str) -> Result<String, Wrong> {
    let address = typed.trim_end_matches('/').to_lowercase();
    let Some(host) = address.strip_prefix("https://") else {
        let error = "Enter an address that starts with https://";
        return Err(Wrong::Address(error.into()));
    };
    let is_other = |it: char| it.is_whitespace() || "/\\?#@%\"'<>".contains(it);
    if host.is_empty() || host.contains(is_other) {
        let error = "Enter only the address of the server, such as https://git.example.com";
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
