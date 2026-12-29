//! Adds command rules to a policy.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::{
    component::{StyledExt, WindowExt, button::Button},
    *,
};
use runtime_protocol::{
    id::{CommandSetId, PolicyId},
    settings::{
        CommandRule, CommandSet, FolderUse, Login, LoginSource, Policy, RequestRule, Rule, Runner,
        SettingId, TokenLogin,
    },
};

use crate::{
    accounts::NameForm,
    command_form::{CommandForm, Draft},
    icons::{self, icon},
    network::{Network, set},
    theme,
    widgets::{
        DIALOG_WIDTH, cancel, choice, dialog_button, dialog_footer, field, is_closing, open_dialog,
    },
};

/// A set of rules that comes with the app, and the command to look at first.
struct Tool {
    name: &'static str,
    command: &'static str,
    commands: fn() -> BTreeMap<String, CommandRule>,
}

const TOOLS: [Tool; 2] = [
    Tool {
        name: "GitHub",
        command: "gh",
        commands: github,
    },
    Tool {
        name: "Terraform",
        command: "terraform",
        commands: terraform,
    },
];

fn github() -> BTreeMap<String, CommandRule> {
    let login = TokenLogin {
        source: LoginSource::Command(words(&["gh", "auth", "token"])),
        variable: "GH_TOKEN".to_owned(),
        address: "https://api.github.com".to_owned(),
        header: "Authorization".to_owned(),
        format: "token {}".to_owned(),
        requests: vec![
            requests("GET", "/**", Rule::Allow),
            requests("POST", "/graphql", Rule::Ask),
        ],
        other_requests: Rule::Deny,
    };
    BTreeMap::from([("gh".to_owned(), by_agent(Some(Login::Token(login))))])
}

fn terraform() -> BTreeMap<String, CommandRule> {
    let variable = "TF_TOKEN_app_terraform_io".to_owned();
    let login = TokenLogin {
        source: LoginSource::Variable(variable.clone()),
        variable,
        address: "https://app.terraform.io".to_owned(),
        header: "Authorization".to_owned(),
        format: "Bearer {}".to_owned(),
        requests: vec![requests("GET", "/**", Rule::Allow)],
        other_requests: Rule::Ask,
    };
    BTreeMap::from([("terraform".to_owned(), by_agent(Some(Login::Token(login))))])
}

fn words(words: &[&str]) -> Vec<String> {
    words.iter().copied().map(str::to_owned).collect()
}

fn requests(method: &str, path: &str, rule: Rule) -> RequestRule {
    RequestRule {
        method: method.to_owned(),
        path: path.to_owned(),
        rule,
    }
}

/// A command that the agent runs in the chat's folder, and that reaches nothing.
fn by_agent(login: Option<Login>) -> CommandRule {
    CommandRule {
        program: None,
        run_by: BTreeSet::from([Runner::Agent]),
        chat_folder: Some(FolderUse::Change),
        folders: BTreeMap::new(),
        sites: BTreeSet::new(),
        environment: BTreeSet::new(),
        login,
    }
}

/// Two sets with rules for the same command.
struct Clash {
    command: String,
    added: String,
    /// `None` if it is not saved, so there is nothing to edit.
    added_id: Option<CommandSetId>,
    other: String,
    other_id: CommandSetId,
}

pub struct AddRules {
    network: Entity<Network>,
    policy: PolicyId,
}

impl AddRules {
    pub fn open(network: Entity<Network>, policy: PolicyId, window: &mut Window, cx: &mut App) {
        let view = cx.new(|_| Self { network, policy });
        open_dialog(
            "Add rules",
            DIALOG_WIDTH,
            view,
            |_, _| {},
            |_| {},
            window,
            cx,
        );
    }

    /// The set of this policy that already has rules for one of the commands.
    fn clash(
        &self,
        added: &str,
        added_id: Option<CommandSetId>,
        commands: &BTreeMap<String, CommandRule>,
        cx: &App,
    ) -> Option<Clash> {
        let network = self.network.read(cx);
        let mut policies = network.policies().into_iter();
        let (_, policy) = policies.find(|(id, _)| *id == self.policy)?;
        let sets = network.command_sets().into_iter();
        let mut used = sets.filter(|(id, _)| policy.command_sets.contains(id));
        used.find_map(|(other_id, other)| {
            let mut commands = commands.keys();
            let command = commands.find(|command| other.commands.contains_key(*command))?;
            Some(Clash {
                command: command.clone(),
                added: added.to_owned(),
                added_id,
                other: other.name,
                other_id,
            })
        })
    }

    fn add_set(
        &self,
        id: CommandSetId,
        added: &CommandSet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if is_closing(window, cx) {
            return;
        }

        window.close_dialog(cx);
        if let Some(clash) = self.clash(&added.name, Some(id), &added.commands, cx) {
            self.explain(clash, window, cx);
            return;
        }

        let policy = self.policy;
        self.network.update(cx, |network, cx| {
            let add = move |network: &Network| {
                network.setting::<CommandSet>(&SettingId::CommandSet(id))?;
                let user = SettingId::Policy(policy);
                let mut policy: Policy = network.setting(&user)?;
                policy.command_sets.insert(id);
                Some(vec![set(user, &policy)])
            };
            network.save(add, cx);
        });
    }

    fn add_tool(&self, tool: &'static Tool, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        window.close_dialog(cx);
        let set = CommandSet {
            name: tool.name.to_owned(),
            commands: (tool.commands)(),
        };
        if let Some(clash) = self.clash(&set.name, None, &set.commands, cx) {
            self.explain(clash, window, cx);
            return;
        }

        self.edit_new(set, tool.command.to_owned(), window, cx);
    }

    fn edit_new(
        &self,
        set: CommandSet,
        command: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let network = self.network.clone();
        let draft = Draft {
            policy: self.policy,
            id: CommandSetId::generate(),
            is_new: true,
            set,
            command,
        };
        window.defer(cx, move |window, cx| {
            CommandForm::open(network, draft, window, cx);
        });
    }

    fn add_own(&self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        window.close_dialog(cx);
        let this = cx.entity();
        let done = move |command: String, window: &mut Window, cx: &mut App| {
            this.update(cx, |this, cx| {
                let set = CommandSet {
                    name: command.clone(),
                    commands: BTreeMap::from([(command.clone(), by_agent(None))]),
                };
                match this.clash(&set.name, None, &set.commands, cx) {
                    Some(clash) => this.explain(clash, window, cx),
                    None => this.edit_new(set, command, window, cx),
                }
            });
        };
        window.defer(cx, move |window, cx| {
            NameForm::open_checked(
                "Your own command",
                "Next",
                "",
                |name| check_command(name).map(SharedString::from),
                window,
                cx,
                done,
            );
        });
    }

    fn explain(&self, clash: Clash, window: &mut Window, cx: &mut Context<Self>) {
        let title = format!("{} can't be added", clash.added);
        let view = cx.new(|_| ClashDialog {
            network: self.network.clone(),
            policy: self.policy,
            clash,
        });
        window.defer(cx, move |window, cx| {
            open_dialog(title, DIALOG_WIDTH, view, |_, _| {}, |_| {}, window, cx);
        });
    }
}

impl Render for AddRules {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let network = self.network.read(cx);
        let policies = network.policies();
        let mut own = policies.iter();
        let own = own.find(|(id, _)| *id == self.policy);
        let own = own.map(|(_, policy)| policy.command_sets.clone());
        let own = own.unwrap_or_default();
        let sets = network.command_sets();
        let others: Vec<Button> = sets
            .iter()
            .filter(|(id, _)| !own.contains(id))
            .map(|(id, set)| {
                let key = ElementId::Name(format!("set-{id}").into());
                let (id, set) = (*id, set.clone());
                choice(key, icon(icons::TERMINAL), set.name.clone(), false, cx).on_click(
                    cx.listener(move |this, _, window, cx| this.add_set(id, &set, window, cx)),
                )
            })
            .collect();
        let tools = TOOLS.iter();
        let tools = tools.filter(|tool| sets.iter().all(|(_, set)| set.name != tool.name));
        let mut tools: Vec<Button> = tools
            .map(|tool| {
                choice(tool.name, icon(icons::TERMINAL), tool.name, false, cx).on_click(
                    cx.listener(move |this, _, window, cx| this.add_tool(tool, window, cx)),
                )
            })
            .collect();
        tools.push(
            choice(
                "own-command",
                icon(icons::ADD),
                "Your own command",
                false,
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| this.add_own(window, cx))),
        );
        let others =
            (!others.is_empty()).then(|| field("Used in your other policies", tiles(others), cx));
        div()
            .v_flex()
            .gap_4()
            .children(others)
            .child(field("Start from a tool", tiles(tools), cx))
            .child(dialog_footer().child(cancel(cx)))
    }
}

struct ClashDialog {
    network: Entity<Network>,
    policy: PolicyId,
    clash: Clash,
}

impl ClashDialog {
    fn edit(&self, name: &str, id: CommandSetId, cx: &mut Context<Self>) -> Button {
        dialog_button(
            ElementId::Name(format!("edit-{id}").into()),
            format!("Edit {name}"),
            cx,
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            if is_closing(window, cx) {
                return;
            }

            window.close_dialog(cx);
            let (network, policy) = (this.network.clone(), this.policy);
            let command = this.clash.command.clone();
            window.defer(cx, move |window, cx| {
                CommandForm::edit(network, policy, id, &command, window, cx);
            });
        }))
    }
}

impl Render for ClashDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Clash {
            command,
            added,
            added_id,
            other,
            other_id,
        } = &self.clash;
        let text = format!(
            "It has rules for {command}, and so does {other} in this policy. Remove {command} from one of them."
        );
        let strong = HighlightStyle {
            font_weight: Some(FontWeight::SEMIBOLD),
            ..HighlightStyle::default()
        };
        let places: Vec<_> = text
            .match_indices(&format!(" {command}"))
            .map(|(at, found)| at + 1..at + found.len())
            .collect();
        let code = theme::code_font(cx);
        let fonts: Vec<_> = places
            .iter()
            .map(|place| (place.clone(), code.clone()))
            .collect();
        let strong = places.into_iter().map(|place| (place, strong));
        let edit_added = added_id.map(|id| self.edit(added, id, cx));
        div()
            .v_flex()
            .gap_4()
            .child(
                div()
                    .id("clash")
                    .test_support()
                    .role(Role::Alert)
                    .aria_label(SharedString::from(text.clone()))
                    .child(
                        StyledText::new(text)
                            .with_highlights(strong)
                            .with_font_family_overrides(fonts),
                    ),
            )
            .child(
                dialog_footer()
                    .child(cancel(cx))
                    .children(edit_added)
                    .child(self.edit(other, *other_id, cx)),
            )
    }
}

fn tiles(tiles: Vec<Button>) -> Div {
    let tiles = tiles.into_iter().map(|tile| tile.w_full());
    div().grid().grid_cols(2).gap_2().children(tiles)
}

fn check_command(name: &str) -> Option<&'static str> {
    let is_wrong = name.contains(|letter: char| letter == '/' || letter.is_whitespace());
    is_wrong.then_some("Enter the name of one program, without its folder or options")
}
