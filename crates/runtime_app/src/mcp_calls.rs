//! The calls that agents made to the tools of MCP servers.

use std::ops::Range;

use gpui_kit::{component::StyledExt, *};
use runtime_client::Answer;
use runtime_protocol::{
    command::{Command, Reply},
    id::MachineId,
    mcp::{
        self, CallFilter, CallPages, CallPosition, GroupFilter, MissingCalls, MissingReason,
        Outcome, RecordedCall,
    },
    settings,
};

use ui_appearance::{palette, pick, problem, quiet_button, select, spoken, times::exact};

use crate::{
    groups,
    icons::{self, icon},
    mcp::one_line,
    network::Network,
    theme,
    tool_rules::title_of,
    widgets::{header, listed, now, row},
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
    /// Whether `calls` are those of all nodes under the chosen filters.
    is_whole: bool,
    missing: Vec<MissingCalls>,
    reading: Option<Task<()>>,
    /// The quick question for the calls of one node, beside the one for all.
    reading_at_once: Option<Task<()>>,
    scroll: UniformListScrollHandle,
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
            is_whole: false,
            missing: Vec::new(),
            reading: None,
            reading_at_once: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    /// Reads the newest calls.
    pub fn read(&mut self, cx: &mut Context<Self>) {
        if !self.is_whole {
            let answer = self.ask(None, cx);
            self.reading_at_once = Some(cx.spawn(async move |this, cx| {
                if let Ok(Reply::Mcp(mcp::Reply::Calls(calls))) = answer.await {
                    let _ = this.update(cx, |this, cx| {
                        this.replace(calls);
                        cx.notify();
                    });
                }
            }));
        }

        self.read_whole(None, cx);
    }

    fn read_filtered(&mut self, cx: &mut Context<Self>) {
        self.is_whole = false;
        self.missing.clear();
        self.read(cx);
    }

    /// Asks for the calls of all nodes: the newest, or those older than `before`.
    fn read_whole(&mut self, before: Option<CallPosition>, cx: &mut Context<Self>) {
        self.failure = None;
        let is_older_page = before.is_some();
        let answer = self.ask(Some(CallPages::Network(before)), cx);
        self.reading = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                match answer {
                    Ok(Reply::Mcp(mcp::Reply::NetworkCalls { calls, missing })) => {
                        this.has_older = calls.len() == AT_ONCE as usize;
                        if let Some(known) = this.calls.as_mut().filter(|_| is_older_page) {
                            known.extend(calls);
                            for more in missing {
                                if this.missing.iter().all(|it| it.node != more.node) {
                                    this.missing.push(more);
                                }
                            }
                        } else {
                            this.take_whole(calls, missing);
                        }
                    }
                    Ok(Reply::Mcp(mcp::Reply::Calls(calls))) => {
                        this.has_older = false;
                        this.take_whole(calls, Vec::new());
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
        let is_busy = self.reading.is_some() || self.failure.is_some();
        if !self.is_whole || !self.has_older || is_busy {
            return;
        }

        let oldest = self.calls.as_ref().and_then(|calls| calls.last());
        let position = oldest.and_then(|call| {
            Some(CallPosition {
                at: call.at,
                node: call.node.clone()?,
                id: call.id,
            })
        });
        if position.is_some() {
            self.read_whole(position, cx);
        }
    }

    fn ask(&self, pages: Option<CallPages>, cx: &App) -> impl Future<Output = Answer> + use<> {
        let filter = CallFilter {
            group: self.group,
            worker: self.worker.clone(),
            limit: AT_ONCE,
            pages,
            ..CallFilter::default()
        };
        let command = Command::Mcp(mcp::Request::ListCalls(filter));
        self.network.read(cx).request(command)
    }

    fn take_whole(&mut self, calls: Vec<RecordedCall>, missing: Vec<MissingCalls>) {
        self.is_whole = true;
        self.reading_at_once = None;
        self.missing = missing;
        self.replace(calls);
    }

    /// Shows these calls, with the call at the top of the view still there.
    fn replace(&mut self, calls: Vec<RecordedCall>) {
        let scroll = self.scroll.0.borrow();
        let offset = scroll.base_handle.offset();
        if let (Some(known), Some(size)) = (&self.calls, scroll.last_item_size)
            && offset.y < px(0.)
            && !known.is_empty()
        {
            let rows = known.len() as f32;
            let top = (-offset.y / size.contents.height * rows) as usize;
            let now = known.get(top).and_then(|seen| {
                calls.iter().position(|call| {
                    let is_same_node = seen.node.is_none() || call.node == seen.node;
                    let is_same_call =
                        (call.id, call.at, call.chat) == (seen.id, seen.at, seen.chat);
                    is_same_node && is_same_call
                })
            });
            let y = now.map_or(px(0.), |now| {
                offset.y - size.contents.height * ((now as f32 - top as f32) / rows)
            });
            scroll.base_handle.set_offset(point(offset.x, y));
        }

        self.calls = Some(calls);
    }

    /// Says for which nodes the list has no calls.
    fn missing_lines(&self, cx: &App) -> Vec<(&'static str, String)> {
        let network = self.network.read(cx);
        let names = |reason: MissingReason| {
            let missing = self.missing.iter().filter(|it| it.reason == reason);
            let names = missing.map(|it| network.machine_name(&it.node).unwrap_or("Removed node"));
            names.collect::<Vec<_>>()
        };
        let unanswered = names(MissingReason::NotAnswered);
        let older = names(MissingReason::OlderVersion);
        let only = names(MissingReason::OnlyItsOwn);
        let mut lines = Vec::new();
        if !unanswered.is_empty() {
            let subject = if unanswered.len() == 1 { "it" } else { "they" };
            let nodes = listed(&unanswered);
            let line = format!("Calls from {nodes} are missing, because {subject} did not answer.");
            lines.push(("calls-not-answered", line));
        }

        if !older.is_empty() {
            let nodes = listed(&older);
            let line = format!("Calls from {nodes} are missing. Update Mycelium Runtime there.");
            lines.push(("calls-older-version", line));
        }

        if !only.is_empty() {
            let nodes = listed(&only);
            let line = format!(
                "Only calls of {nodes} are shown. Update Mycelium Runtime there to see those of all nodes."
            );
            lines.push(("calls-only-one", line));
        }

        lines
    }

    /// Why a whole list has no calls, unless the lines about missing nodes say all.
    fn nothing_to_show(&self, cx: &App) -> Option<&'static str> {
        if self.missing.is_empty() {
            let is_filtered = self.group != GroupFilter::Any || self.worker.is_some();
            return Some(match is_filtered {
                true => "No calls match",
                false => "There are no calls yet",
            });
        }

        let network = self.network.read(cx);
        let mut machines = network.machines().unwrap_or_default().iter();
        let has_others = machines.any(|machine| {
            let saved = network.machine(&machine.machine);
            let records = saved.is_some_and(|it| it.role == settings::Role::ControlPlane);
            records && self.missing.iter().all(|it| it.node != machine.machine)
        });
        let mut missing = self.missing.iter();
        let is_one_alone = missing.any(|it| it.reason == MissingReason::OnlyItsOwn);
        (has_others && !is_one_alone).then_some("No calls on the other nodes")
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
                let server = one_line(&call.server_name);
                let label =
                    format!("{time} UTC, {server}, {tool}, {group_name}, {machine}, {result}");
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
                    div().truncate().child(server),
                    div().truncate().child(tool),
                    group,
                    div().truncate().child(machine.to_owned()),
                    result,
                ];
                let id = match &call.node {
                    Some(node) => format!("call-{node}-{}", call.id),
                    None => format!("call-{}", call.id),
                };
                columns(row(cx).h(ui_appearance::row(px(42.), cx)), cells, cx)
                    .id(ElementId::Name(id.into()))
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
        let chosen = self.group;
        let group = select("group", "Group", None, name_of(&groups, &chosen), cx);
        let options: Vec<(SharedString, GroupFilter, bool)> = groups
            .iter()
            .map(|(name, filter)| (name.clone(), *filter, *filter == chosen))
            .collect();
        let group = pick(group, options, move |group, _, cx| {
            page.update(cx, |page, cx| {
                page.group = group;
                page.read_filtered(cx);
            });
        });
        let page = cx.entity();
        let chosen = self.worker.clone();
        let node = select("node", "Node", None, name_of(&nodes, &chosen), cx);
        let options: Vec<(SharedString, Option<MachineId>, bool)> = nodes
            .iter()
            .map(|(name, worker)| (name.clone(), worker.clone(), *worker == chosen))
            .collect();
        let node = pick(node, options, move |worker, _, cx| {
            page.update(cx, |page, cx| {
                page.worker = worker;
                page.read_filtered(cx);
            });
        });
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
        let is_unanswered = self
            .missing
            .iter()
            .any(|it| it.reason == MissingReason::NotAnswered);
        let can_try_again = self.failure.is_some() || is_unanswered;
        let lines = self.missing_lines(cx);
        let notices = (can_try_again || !lines.is_empty()).then(|| {
            let failure = self.failure.clone();
            let failure = failure.map(|failure| problem("calls", failure, cx));
            let lines = lines.into_iter().map(|(id, line)| {
                let shown = div().text_color(colours.muted).child(line.clone());
                spoken(shown, id, Role::Status, line)
            });
            div()
                .v_flex()
                .items_start()
                .gap_3()
                .px(px(20.))
                .py_3()
                .children(failure)
                .children(lines)
                .children(can_try_again.then(|| {
                    quiet_button("read-again", "Try again", cx)
                        .on_click(cx.listener(|this, _, _, cx| this.read_whole(None, cx)))
                }))
        });
        let count = self.calls.as_ref().map(Vec::len);
        let is_empty = count == Some(0);
        let nothing = (is_empty && self.is_whole)
            .then(|| self.nothing_to_show(cx))
            .flatten()
            .map(|text| {
                let shown = div().px(px(20.)).text_color(colours.muted).child(text);
                spoken(shown, "no-calls", Role::Label, text)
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
                        .track_scroll(&self.scroll)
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
            .children(notices)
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
