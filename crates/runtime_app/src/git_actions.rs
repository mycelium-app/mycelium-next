//! What chats did on the Git servers.

use gpui_kit::*;
use runtime_protocol::{
    command::{Command, Reply},
    git::{self, Action, ActionFilter, GitRef, RecordedAction},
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

impl Recorded for RecordedAction {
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
    const TABLE_WIDTH: Pixels = px(680.);
    const COLUMNS: &'static [(&'static str, f32)] =
        &[("Tool", 0.7), ("Action", 0.6), ("Repository", 1.6)];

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
        }))
    }

    fn answered(reply: Reply) -> Option<Answered<Self>> {
        let Reply::Git(git::Reply::Actions { actions, missing }) = reply else {
            return None;
        };
        Some(Answered {
            records: actions,
            missing,
            is_of_all: true,
        })
    }

    fn facts(&self) -> Facts<'_> {
        Facts {
            id: self.id,
            at: self.at,
            chat: self.chat,
            group: self.group,
            worker: &self.worker,
            node: Some(&self.node),
            outcome: self.outcome,
        }
    }

    fn cells(&self, _: &Network, cx: &App) -> Vec<(Div, String)> {
        let tool = one_line(&self.tool_name);
        let action = match self.action {
            Action::Clone => "Clone",
            Action::Fetch => "Fetch",
            Action::Push => "Push",
            Action::Delete => "Delete",
        };
        let repository = one_line(&self.repository);
        let refs: Vec<String> = self.refs.iter().map(name_of).collect();
        let refs = (!refs.is_empty()).then(|| refs.join(", "));
        let said = [Some(repository.clone()), refs.clone()];
        let said: Vec<String> = said.into_iter().flatten().collect();
        let muted = palette(cx).muted;
        let shown = div()
            .flex()
            .flex_wrap()
            .gap_x_2()
            .line_height(ui_appearance::text(px(18.), cx))
            .child(div().max_w_full().truncate().child(repository))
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
