//! Texts and small dialogs about a person's own sign-in to a server.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    component::{
        StyledExt, WindowExt,
        button::{Button, ButtonVariants},
    },
    *,
};
use runtime_client::Answer;
use runtime_protocol::{
    command::{Command, Reply},
    id::McpServerId,
    mcp::{self, PersonAccess, PersonState, ServerStatus},
};

use ui_appearance::spoken;

use crate::{
    network::{Network, Refused},
    widgets::{DIALOG_WIDTH, confirm_or, dialog_button, dialog_footer, is_closing, open_dialog},
};

/// Whether an address that a server gave may be opened: one with `https`, or one with
/// `http` on this machine.
pub fn can_open(address: &str) -> bool {
    if let Some(rest) = address.strip_prefix("https://") {
        return !rest.is_empty();
    }

    let Some(rest) = address.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
    let mut hosts = ["localhost", "127.0.0.1", "[::1]"].iter();
    hosts.any(|host| {
        authority.strip_prefix(host).is_some_and(|port| {
            let digits = port.strip_prefix(':');
            port.is_empty()
                || digits.is_some_and(|digits| {
                    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
                })
        })
    })
}

/// The person's access to a server that has a sign-in of theirs.
pub fn signed_in(status: &ServerStatus) -> Option<&PersonAccess> {
    let person = status.person.as_ref()?;
    let is_signed_in = status.signed_in_for.is_some() || person.state == PersonState::SignedIn;
    is_signed_in.then_some(person)
}

/// What to add where a sign-in ends, about the groups that were matched in it.
pub fn matches_lost(person: &PersonAccess) -> &'static str {
    if person.deletes_matches {
        " Your matched groups there are deleted."
    } else {
        ""
    }
}

/// Where a person ends a sign-in that Runtime could not end.
pub fn where_to_remove(removed_at: Option<&str>) -> String {
    match removed_at {
        Some(place) => format!("Remove Mycelium Runtime there under {place}."),
        None => "Remove Mycelium Runtime there.".to_owned(),
    }
}

/// The page where the groups of a new sign-in are matched, as Runtime now tells it.
pub fn match_groups_after(
    network: &Network,
    server: McpServerId,
) -> impl Future<Output = Option<String>> + use<> {
    let answer = network.request(Command::ListMcpServers);
    async move {
        let Ok(Reply::McpServers(servers)) = answer.await else {
            return None;
        };
        let status = servers.into_iter().find(|known| known.server == server)?;
        status.person?.match_groups.filter(|page| can_open(page))
    }
}

/// Offers the page where a person matches the groups after a sign-in.
pub struct MatchGroups {
    name: String,
    address: String,
}

impl MatchGroups {
    pub fn open(name: String, address: String, window: &mut Window, cx: &mut App) {
        let title = format!("Signed in to {name}");
        let view = cx.new(|_| Self { name, address });
        let submit = view.clone();
        open_dialog(
            title,
            DIALOG_WIDTH,
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            |_| {},
            window,
            cx,
        );
    }

    fn submit(&self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        window.close_dialog(cx);
        cx.open_url(&self.address);
    }
}

impl Render for MatchGroups {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = &self.name;
        let text = format!(
            "Choose in {name} which of its groups belongs to each of yours. Until then, chats of a group without a match see nothing there."
        );
        div()
            .v_flex()
            .gap_4()
            .child(spoken(
                div().child(text.clone()),
                "match-groups",
                Role::Note,
                text,
            ))
            .child(
                dialog_footer()
                    .child(
                        dialog_button("later", "Later", cx)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("match")
                            .primary()
                            .label(format!("Match groups in {name}"))
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

#[derive(Clone)]
struct Replacement {
    network: Entity<Network>,
    server: McpServerId,
    attempt: String,
    is_unanswered: Rc<Cell<bool>>,
}

impl Replacement {
    /// Sends the first answer, and none after it.
    fn answer(&self, replace: bool, cx: &App) -> Option<impl Future<Output = Answer> + use<>> {
        self.is_unanswered.replace(false).then(|| {
            let command = Command::Mcp(mcp::Request::ReplaceSignIn {
                server: self.server,
                attempt: self.attempt.clone(),
                replace,
            });
            self.network.read(cx).request(command)
        })
    }
}

/// Asks before the sign-in of what is likely another person is replaced.
pub fn ask_to_replace(
    network: Entity<Network>,
    server: McpServerId,
    name: String,
    attempt: String,
    window: &mut Window,
    cx: &mut App,
) {
    let mut consequence = format!("Chats will use {name} as the new person.");
    let person = network.read(cx).mcp_status(server).and_then(signed_in);
    if person.is_some_and(|person| person.deletes_matches) {
        consequence.push_str(" The groups matched for the current sign-in are deleted.");
    }

    let replacement = Replacement {
        network,
        server,
        attempt,
        is_unanswered: Rc::new(Cell::new(true)),
    };
    let quitting = replacement.clone();
    cx.on_app_quit(move |cx| {
        let answer = quitting.answer(false, cx);
        async move {
            if let Some(answer) = answer {
                drop(answer.await);
            }
        }
    })
    .detach();

    let title = format!("Replace the sign-in to {name}?");
    confirm_or(
        title,
        consequence,
        "Replace",
        window,
        cx,
        move |replace, window, cx| {
            let answer = replacement.answer(replace, cx);
            let Some(answer) = answer.filter(|_| replace) else {
                return;
            };
            let network = replacement.network.clone();
            let name = name.clone();
            window
                .spawn(cx, async move |cx| {
                    match answer.await {
                        Ok(Reply::Mcp(mcp::Reply::SignedIn {
                            kept_matches: false,
                        })) => {
                            let page = network
                                .update(cx, |network, _| match_groups_after(network, server));
                            if let Some(page) = page.await {
                                let _ = cx.update(|window, cx| {
                                    MatchGroups::open(name, page, window, cx);
                                });
                            }
                        }
                        Ok(_) => {}
                        Err(error) => network.update(cx, |_, cx| {
                            cx.emit(Refused {
                                title: "The sign-in was not replaced".to_owned(),
                                message: error.to_string(),
                                again: None,
                            });
                        }),
                    }

                    network.update(cx, |network, cx| network.refresh(cx));
                })
                .detach();
        },
    );
}
