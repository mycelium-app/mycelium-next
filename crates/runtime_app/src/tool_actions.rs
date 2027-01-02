//! What chats did with the Tools.

use gpui_kit::*;
use runtime_protocol::{
    bao,
    command::{Command, Reply},
    git::{self, Action, ActionFilter, GitRef},
    id::Timestamp,
    mcp::CallPages,
};
use ui_appearance::palette;

use crate::{
    mcp::one_line,
    network::Network,
    records::{Answered, Facts, Filter, Recorded, Words},
};

/// The last time and ID that a database can hold.
const LAST: u64 = i64::MAX.unsigned_abs();

pub enum ToolAction {
    Git(git::RecordedAction),
    Bao(bao::RecordedAction),
}

impl Recorded for ToolAction {
    const WORDS: Words = Words {
        title: "Activity",
        list: "list-of-actions",
        many: "activity",
        are: "is",
        those: "that",
        none: "There is no activity yet",
        none_match: "No activity matches",
        none_elsewhere: "No activity on the other nodes",
    };
    const TABLE_WIDTH: Pixels = px(760.);
    const COLUMNS: &'static [(&'static str, f32)] =
        &[("Tool", 1.1), ("Action", 0.5), ("Repository or path", 1.7)];

    fn command(filter: Filter) -> Command {
        let newest = CallPages::Node {
            at: Timestamp(LAST),
            id: LAST,
        };
        Command::Git(git::Request::ListActions(ActionFilter {
            group: filter.group,
            worker: filter.worker,
            chat: None,
            tool: None,
            limit: filter.limit,
            pages: filter.pages.unwrap_or(newest),
            with_bao: true,
        }))
    }

    fn answered(reply: Reply) -> Option<Answered<Self>> {
        let Reply::Git(git::Reply::Actions {
            actions,
            bao_actions,
            missing,
        }) = reply
        else {
            return None;
        };
        let bao = bao_actions.into_iter().map(Self::Bao);
        let mut records: Vec<Self> = actions.into_iter().map(Self::Git).chain(bao).collect();
        records.sort_by(|one, other| {
            let (one, other) = (one.facts(), other.facts());
            let by_time = other.at.cmp(&one.at);
            let by_node = by_time.then_with(|| one.node.cmp(&other.node));
            by_node.then_with(|| other.id.cmp(&one.id))
        });
        Some(Answered {
            records,
            missing,
            is_of_all: true,
        })
    }

    fn facts(&self) -> Facts<'_> {
        match self {
            Self::Git(action) => Facts {
                id: action.id,
                at: action.at,
                chat: action.chat,
                group: action.group,
                worker: &action.worker,
                node: Some(&action.node),
                outcome: action.outcome,
            },
            Self::Bao(action) => Facts {
                id: action.id,
                at: action.at,
                chat: action.chat,
                group: action.group,
                worker: &action.worker,
                node: Some(&action.node),
                outcome: action.outcome,
            },
        }
    }

    fn cells(&self, _: &Network, cx: &App) -> Vec<(Div, String)> {
        let (tool, action, place, refs) = match self {
            Self::Git(did) => {
                let action = match did.action {
                    Action::Clone => "Clone",
                    Action::Fetch => "Fetch",
                    Action::Push => "Push",
                    Action::Delete => "Delete",
                };
                let refs: Vec<String> = did.refs.iter().map(name_of).collect();
                let refs = (!refs.is_empty()).then(|| refs.join(", "));
                (&did.tool_name, action, &did.repository, refs)
            }
            Self::Bao(did) => {
                let action = match did.action {
                    bao::Action::Read => "Read",
                    bao::Action::List => "List",
                    bao::Action::Write => "Write",
                    bao::Action::Delete => "Delete",
                };
                (&did.tool_name, action, &did.path, None)
            }
        };
        let (tool, place) = (one_line(tool), one_line(place));
        let said = [Some(place.clone()), refs.clone()];
        let said: Vec<String> = said.into_iter().flatten().collect();
        let muted = palette(cx).muted;
        let shown = div()
            .flex()
            .flex_wrap()
            .gap_x_2()
            .line_height(ui_appearance::text(px(18.), cx))
            .child(div().max_w_full().truncate().child(place))
            .children(refs.map(|refs| {
                let refs = div().max_w_full().truncate().child(refs);
                refs.text_color(muted)
            }));
        vec![
            (div().truncate().child(tool.clone()), tool),
            (div().truncate().child(action), action.to_owned()),
            (shown, said.join(", ")),
        ]
    }
}

fn name_of(git_ref: &GitRef) -> String {
    match git_ref {
        GitRef::Branch(name) | GitRef::Other(name) => one_line(name),
        GitRef::Tag(name) => format!("tag {}", one_line(name)),
    }
}
