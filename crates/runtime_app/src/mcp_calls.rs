//! The calls that agents made to the tools of MCP servers.

use gpui_kit::*;
use runtime_protocol::{
    command::{Command, Reply},
    mcp::{self, CallFilter, RecordedCall},
};

use crate::{
    mcp::one_line,
    network::Network,
    records::{Answered, Facts, Filter, Recorded, Words},
    tool_rules::title_of,
};

impl Recorded for RecordedCall {
    const WORDS: Words = Words {
        title: "Calls",
        list: "list-of-calls",
        many: "calls",
        are: "are",
        those: "those",
        none: "There are no calls yet",
        none_match: "No calls match",
        none_elsewhere: "No calls on the other nodes",
    };
    const TABLE_WIDTH: Pixels = px(620.);
    const COLUMNS: &'static [(&'static str, f32)] = &[("Server", 0.8), ("Tool", 1.25)];

    fn command(filter: Filter) -> Command {
        Command::Mcp(mcp::Request::ListCalls(CallFilter {
            group: filter.group,
            worker: filter.worker,
            limit: filter.limit,
            pages: filter.pages,
            ..CallFilter::default()
        }))
    }

    fn answered(reply: Reply) -> Option<Answered<Self>> {
        let Reply::Mcp(reply) = reply else {
            return None;
        };
        let (records, missing, is_of_all) = match reply {
            mcp::Reply::NetworkCalls { calls, missing } => (calls, missing, true),
            mcp::Reply::Calls(calls) => (calls, Vec::new(), false),
            _ => return None,
        };
        Some(Answered {
            records,
            missing,
            is_of_all,
        })
    }

    fn facts(&self) -> Facts<'_> {
        Facts {
            id: self.id,
            at: self.at,
            chat: self.chat,
            group: self.group,
            worker: &self.worker,
            node: self.node.as_ref(),
            outcome: self.outcome,
        }
    }

    fn cells(&self, network: &Network, _: &App) -> Vec<(Div, String)> {
        let status = network.mcp_status(self.tool.server);
        let mut tools = status.iter().flat_map(|status| &status.tools);
        let tool = tools.find(|tool| tool.tool == self.tool.tool);
        let tool = tool.map_or_else(|| self.tool.tool.clone(), title_of);
        let names = [one_line(&self.server_name), tool];
        let cells = names.map(|name| (div().truncate().child(name.clone()), name));
        cells.into()
    }
}
