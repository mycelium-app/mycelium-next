//! The calls that agents made to the tools of MCP servers.

use std::ops::Range;

use gpui_kit::{
    component::{StyledExt, button::Button},
    *,
};
use runtime_protocol::{
    command::{Command, Reply},
    id::MachineId,
    mcp::{self, CallFilter, GroupFilter, Outcome, RecordedCall},
};

use ui_appearance::{palette, times::exact};

use crate::{
    groups,
    icons::{self, icon},
    network::Network,
    theme,
    tool_rules::title_of,
    widgets::{header, now, pick, problem, row, select},
};

const AT_ONCE: u32 = 100;
const TABLE_WIDTH: f32 = 620.;

pub struct CallsPage {
    network: Entity<Network>,
    group: GroupFilter,
    worker: Option<MachineId>,
    /// `None` until Runtime has answered.
    calls: Option<Vec<RecordedCall>>,
    has_older: bool,
    failure: Option<SharedString>,
    reading: Option<Task<()>>,
}

impl CallsPage {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |_, _, cx| cx.notify()).detach();
        Self {
            network,
            group: GroupFilter::Any,
            worker: None,
            calls: None,
            has_older: false,
            failure: None,
            reading: None,
        }
    }

    /// Reads the newest calls.
    pub fn read(&mut self, cx: &mut Context<Self>) {
        self.read_before(None, cx);
    }

    fn read_before(&mut self, before: Option<u64>, cx: &mut Context<Self>) {
        self.failure = None;
        let filter = CallFilter {
            group: self.group,
            worker: self.worker.clone(),
            before,
            limit: AT_ONCE,
            ..CallFilter::default()
        };
        let command = Command::Mcp(mcp::Request::ListCalls(filter));
        let answer = self.network.read(cx).request(command);
        self.reading = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                match answer {
                    Ok(Reply::Mcp(mcp::Reply::Calls(calls))) => {
                        this.has_older = calls.len() == AT_ONCE as usize;
                        match (&mut this.calls, before) {
                            (Some(known), Some(_)) => known.extend(calls),
                            _ => this.calls = Some(calls),
                        }
                    }
                    Ok(_) => {}
                    Err(error) => this.failure = Some(error.to_string().into()),
                }

                cx.notify();
            });
        }));
        cx.notify();
    }

    fn read_older(&mut self, cx: &mut Context<Self>) {
        let oldest = self.calls.as_ref().and_then(|calls| calls.last());
        let oldest = oldest.map(|call| call.id);
        if oldest.is_some() && self.has_older && self.reading.is_none() && self.failure.is_none() {
            self.read_before(oldest, cx);
        }
    }

    fn rows(&mut self, shown: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let known = self.calls.as_ref().map_or(0, Vec::len);
        if shown.end == known {
            let page = cx.entity();
            cx.defer(move |cx| page.update(cx, |page, cx| page.read_older(cx)));
        }

        let network = self.network.read(cx);
        let groups = network.groups();
        let calls = self.calls.iter().flatten().skip(shown.start);
        calls
            .take(shown.len())
            .map(|call| {
                let status = network.mcp_status(call.tool.server);
                let mut tools = status.iter().flat_map(|status| &status.tools);
                let tool = tools.find(|tool| tool.tool == call.tool.tool);
                let tool = tool.map_or_else(|| call.tool.tool.clone(), title_of);
                let mut known = groups.iter();
                let group = known.find(|(id, _)| *id == call.group);
                let group_name = group.map_or("Deleted group", |(_, group)| group.name.as_str());
                let picture = group.map(|(id, group)| groups::picture(*id, group, px(20.), cx));
                let machine = network.machine_name(&call.worker).unwrap_or("Removed node");
                let time = exact(call.at.0, &now());
                let (picture_of_result, colour, result) = outcome(call.outcome, cx);
                let label = format!(
                    "{time} UTC, {}, {tool}, {group_name}, {machine}, {result}",
                    call.server_name
                );
                let group = div()
                    .h_flex()
                    .gap(px(7.))
                    .children(picture)
                    .child(div().truncate().child(group_name.to_owned()));
                let result = div()
                    .h_flex()
                    .gap(px(7.))
                    .text_color(colour)
                    .children(picture_of_result.map(|it| icon(it).size_4().flex_none()))
                    .child(result);
                let cells = [
                    div().child(time),
                    div().truncate().child(call.server_name.clone()),
                    div().truncate().child(tool),
                    group,
                    div().truncate().child(machine.to_owned()),
                    result,
                ];
                columns(row(cx).h(ui_appearance::row(px(42.), cx)), cells, cx)
                    .id(ElementId::Name(format!("call-{}", call.id).into()))
                    .test_support()
                    .role(Role::Row)
                    .aria_label(SharedString::from(label))
                    .into_any_element()
            })
            .collect()
    }

    fn filters(&self, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let network = self.network.read(cx);
        let mut groups: Vec<(SharedString, GroupFilter)> =
            vec![("All groups".into(), GroupFilter::Any)];
        groups.extend(network.groups().into_iter().map(|(id, group)| {
            let filter = id.map_or(GroupFilter::NoGroup, GroupFilter::Group);
            (group.name.into(), filter)
        }));
        let mut nodes: Vec<(SharedString, Option<MachineId>)> = vec![("All nodes".into(), None)];
        let machines = network.machines().unwrap_or_default().iter();
        nodes.extend(machines.map(|machine| {
            let id = machine.machine.clone();
            (machine.name.clone().into(), Some(id))
        }));

        let page = cx.entity();
        let group = select("group", "Group", name_of(&groups, &self.group), cx);
        let group = pick(group, groups, Some(self.group), move |group, _, cx| {
            page.update(cx, |page, cx| {
                page.group = group;
                page.read(cx);
            });
        });
        let page = cx.entity();
        let node = select("node", "Node", name_of(&nodes, &self.worker), cx);
        let node = pick(
            node,
            nodes,
            Some(self.worker.clone()),
            move |worker, _, cx| {
                page.update(cx, |page, cx| {
                    page.worker = worker;
                    page.read(cx);
                });
            },
        );
        [group.into_any_element(), node.into_any_element()]
    }
}

fn name_of<T: PartialEq>(options: &[(SharedString, T)], chosen: &T) -> SharedString {
    let mut options = options.iter();
    let option = options.find(|(_, option)| option == chosen);
    option.map_or("Deleted".into(), |(name, _)| name.clone())
}

impl Render for CallsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let filters = self.filters(cx);
        let filters = filters.map(|filter| {
            div()
                .w(ui_appearance::text(px(140.), cx))
                .flex_none()
                .child(filter)
        });
        let titles = ["Time, UTC", "Server", "Tool", "Group", "Node", "Result"];
        let titles = columns(
            row(cx)
                .min_h(ui_appearance::row(px(30.), cx))
                .border_t_0()
                .text_size(theme::small_text(cx))
                .text_color(colours.muted),
            titles.map(|title| div().child(title)),
            cx,
        );
        let failure = self.failure.clone().map(|failure| {
            div()
                .v_flex()
                .items_start()
                .gap_3()
                .px(px(20.))
                .py_3()
                .child(problem("calls", failure, cx))
                .child(
                    Button::new("read-again")
                        .label("Try again")
                        .on_click(cx.listener(|this, _, _, cx| this.read(cx))),
                )
        });
        let count = self.calls.as_ref().map(Vec::len);
        let is_empty = count == Some(0);
        let is_filtered = self.group != GroupFilter::Any || self.worker.is_some();
        let nothing = is_empty.then(|| {
            let text = match is_filtered {
                true => "No calls match",
                false => "There are no calls yet",
            };
            div().px(px(20.)).text_color(colours.muted).child(text)
        });
        let list = count.filter(|_| !is_empty).map(|count| {
            let rows = cx.processor(|this, shown, _, cx| this.rows(shown, cx));
            let table = div()
                .v_flex()
                .size_full()
                .min_w(ui_appearance::text(px(TABLE_WIDTH), cx))
                .child(titles)
                .child(
                    uniform_list("list-of-calls", count, rows)
                        .test_support()
                        .flex_1()
                        .min_h_0(),
                );
            div()
                .id("table")
                .flex_1()
                .min_h_0()
                .overflow_x_scroll()
                .child(table)
        });
        div()
            .v_flex()
            .size_full()
            .child(header("Calls", cx).gap(px(10.)).children(filters))
            .children(failure)
            .children(nothing)
            .children(list)
    }
}

fn columns(row: Div, cells: [Div; 6], cx: &App) -> Div {
    let [time, server, tool, group, node, result] = cells;
    let cell = |cell: Div, share: f32| {
        cell.flex_grow(share)
            .flex_basis(px(0.))
            .min_w_0()
            .overflow_hidden()
    };
    row.w_full()
        .child(time.w(ui_appearance::text(px(100.), cx)).flex_none())
        .child(cell(server, 0.8))
        .child(cell(tool, 1.25))
        .child(cell(group, 1.05))
        .child(cell(node, 0.6))
        .child(cell(result, 1.5))
}

fn outcome(outcome: Outcome, cx: &App) -> (Option<&'static [u8]>, Hsla, &'static str) {
    let colours = *palette(cx);
    let (picture, colour, text) = match outcome {
        Outcome::Succeeded => (icons::CHECK, colours.good, "Done"),
        Outcome::Unfinished => return (None, colours.muted, "Not finished"),
        Outcome::Cancelled => return (None, colours.muted, "Cancelled"),
        Outcome::ToolFailed => (icons::WARNING, colours.bad, "Failed"),
        Outcome::ServerFailed => (icons::WARNING, colours.bad, "No result"),
        Outcome::Denied => (icons::WARNING, colours.bad, "Denied"),
        Outcome::Rejected => (icons::WARNING, colours.bad, "Rejected by you"),
        Outcome::NotAnswered => (icons::WARNING, colours.bad, "No answer"),
    };
    (Some(picture), colour, text)
}
