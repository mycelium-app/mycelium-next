//! A table of what chats did, newest first, as the control plane nodes recorded it.

use std::ops::Range;

use gpui_kit::{component::StyledExt, *};
use runtime_client::Answer;
use runtime_protocol::{
    command::{Command, Reply},
    id::{ChatId, GroupId, MachineId, Timestamp},
    mcp::{CallPages, CallPosition, GroupFilter, MissingCalls, MissingReason, Outcome},
    settings,
};

use ui_appearance::{
    palette, pick, pick_pictured, problem, quiet_button, select, spoken, times::exact,
};

use crate::{
    groups,
    icons::{self, icon},
    looks::symbol_of,
    network::Network,
    theme,
    widgets::{header_with, listed, now, row},
};

const AT_ONCE: u32 = 100;

/// How a page speaks of its records.
pub struct Words {
    pub title: &'static str,
    /// The ID of the list.
    pub list: &'static str,
    /// In the middle of a sentence.
    pub many: &'static str,
    pub are: &'static str,
    pub those: &'static str,
    pub none: &'static str,
    pub none_match: &'static str,
    pub none_elsewhere: &'static str,
}

/// What a person chose to see.
pub struct Filter {
    pub group: GroupFilter,
    pub worker: Option<MachineId>,
    pub limit: u32,
    /// `None` asks one node for its newest, which it answers at once.
    pub pages: Option<CallPages>,
}

pub struct Answered<R> {
    pub records: Vec<R>,
    pub missing: Vec<MissingCalls>,
    /// `false` if they are those of one node, although all were asked.
    pub is_of_all: bool,
}

/// What every record has.
pub struct Facts<'a> {
    pub id: u64,
    pub at: Timestamp,
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub worker: &'a MachineId,
    pub node: Option<&'a MachineId>,
    pub outcome: Outcome,
}

/// Something that a page shows in a table. Each kind has columns of its own between the
/// time and the group.
pub trait Recorded: Sized + 'static {
    const WORDS: Words;
    const TABLE_WIDTH: Pixels;
    /// Their titles, and the shares of the width that they take.
    const COLUMNS: &'static [(&'static str, f32)];

    fn command(filter: Filter) -> Command;
    /// `None` if this answers something else.
    fn answered(reply: Reply) -> Option<Answered<Self>>;
    fn facts(&self) -> Facts<'_>;
    /// What is in its own columns, as it is drawn and as it is said.
    fn cells(&self, network: &Network, cx: &App) -> Vec<(Div, String)>;
}

pub struct RecordsPage<R> {
    network: Entity<Network>,
    group: GroupFilter,
    worker: Option<MachineId>,
    /// `None` until Runtime has answered.
    records: Option<Vec<R>>,
    has_older: bool,
    failure: Option<SharedString>,
    /// Whether `records` are those of all nodes under the chosen filters.
    is_whole: bool,
    missing: Vec<MissingCalls>,
    reading: Option<Task<()>>,
    /// The quick question for the records of one node, beside the one for all.
    reading_at_once: Option<Task<()>>,
    scroll: UniformListScrollHandle,
}

impl<R: Recorded> RecordsPage<R> {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |_, _, cx| cx.notify()).detach();
        Self {
            network,
            group: GroupFilter::Any,
            worker: None,
            records: None,
            has_older: false,
            failure: None,
            is_whole: false,
            missing: Vec::new(),
            reading: None,
            reading_at_once: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    /// Reads the newest records.
    pub fn read(&mut self, cx: &mut Context<Self>) {
        if !self.is_whole {
            let answer = self.ask(None, cx);
            self.reading_at_once = Some(cx.spawn(async move |this, cx| {
                if let Some(answered) = answer.await.ok().and_then(R::answered) {
                    let _ = this.update(cx, |this, cx| {
                        this.replace(answered.records);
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

    /// Asks for the records of all nodes: the newest, or those older than `before`.
    fn read_whole(&mut self, before: Option<CallPosition>, cx: &mut Context<Self>) {
        self.failure = None;
        let is_older_page = before.is_some();
        let answer = self.ask(Some(CallPages::Network(before)), cx);
        self.reading = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                match answer.map(R::answered) {
                    Ok(Some(answered)) => {
                        let Answered {
                            records,
                            missing,
                            is_of_all,
                        } = answered;
                        this.has_older = is_of_all && records.len() == AT_ONCE as usize;
                        let is_more = is_older_page && is_of_all;
                        if let Some(known) = this.records.as_mut().filter(|_| is_more) {
                            known.extend(records);
                            for more in missing {
                                if this.missing.iter().all(|it| it.node != more.node) {
                                    this.missing.push(more);
                                }
                            }
                        } else {
                            this.is_whole = true;
                            this.reading_at_once = None;
                            this.missing = missing;
                            this.replace(records);
                        }
                    }
                    Ok(None) => {}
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

        let oldest = self.records.as_ref().and_then(|records| records.last());
        let position = oldest.and_then(|record| {
            let facts = record.facts();
            Some(CallPosition {
                at: facts.at,
                node: facts.node?.clone(),
                id: facts.id,
            })
        });
        if position.is_some() {
            self.read_whole(position, cx);
        }
    }

    fn ask(&self, pages: Option<CallPages>, cx: &App) -> impl Future<Output = Answer> + use<R> {
        let command = R::command(Filter {
            group: self.group,
            worker: self.worker.clone(),
            limit: AT_ONCE,
            pages,
        });
        self.network.read(cx).request(command)
    }

    /// Shows these records, with the one at the top of the view still there.
    fn replace(&mut self, records: Vec<R>) {
        let scroll = self.scroll.0.borrow();
        let offset = scroll.base_handle.offset();
        if let (Some(known), Some(size)) = (&self.records, scroll.last_item_size)
            && offset.y < px(0.)
            && !known.is_empty()
        {
            let rows = known.len() as f32;
            let top = (-offset.y / size.contents.height * rows) as usize;
            let now = known.get(top).and_then(|seen| {
                let seen = seen.facts();
                records.iter().position(|record| {
                    let new = record.facts();
                    let is_same_node = seen.node.is_none() || new.node == seen.node;
                    let is_same = (new.id, new.at, new.chat) == (seen.id, seen.at, seen.chat);
                    is_same_node && is_same
                })
            });
            let y = now.map_or(px(0.), |now| {
                offset.y - size.contents.height * ((now as f32 - top as f32) / rows)
            });
            scroll.base_handle.set_offset(point(offset.x, y));
        }

        self.records = Some(records);
    }

    /// Says for which nodes the list has no records.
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
        let Words {
            title,
            many,
            are,
            those,
            ..
        } = R::WORDS;
        let mut lines = Vec::new();
        if !unanswered.is_empty() {
            let subject = if unanswered.len() == 1 { "it" } else { "they" };
            let nodes = listed(&unanswered);
            let line =
                format!("{title} from {nodes} {are} missing, because {subject} did not answer.");
            lines.push(("not-answered", line));
        }

        if !older.is_empty() {
            let nodes = listed(&older);
            let line =
                format!("{title} from {nodes} {are} missing. Update Mycelium Runtime there.");
            lines.push(("older-version", line));
        }

        if !only.is_empty() {
            let nodes = listed(&only);
            let line = format!(
                "Only {many} of {nodes} {are} shown. Update Mycelium Runtime there to see {those} of all nodes."
            );
            lines.push(("only-one", line));
        }

        lines
    }

    /// Why a whole list has no records, unless the lines about missing nodes say all.
    fn nothing_to_show(&self, cx: &App) -> Option<&'static str> {
        if self.missing.is_empty() {
            let is_filtered = self.group != GroupFilter::Any || self.worker.is_some();
            return Some(match is_filtered {
                true => R::WORDS.none_match,
                false => R::WORDS.none,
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
        (has_others && !is_one_alone).then_some(R::WORDS.none_elsewhere)
    }

    fn rows(&mut self, shown: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let known = self.records.as_ref().map_or(0, Vec::len);
        if shown.end == known {
            let page = cx.entity();
            cx.defer(move |cx| page.update(cx, |page, cx| page.read_older(cx)));
        }

        let network = self.network.read(cx);
        let groups = network.groups();
        let records = self.records.iter().flatten().skip(shown.start);
        records
            .take(shown.len())
            .map(|record| {
                let facts = record.facts();
                let mut known = groups.iter();
                let group = known.find(|(id, _)| *id == facts.group);
                let group_name = group.map_or("Deleted group", |(_, group)| group.name.as_str());
                let picture = group.map(|(id, group)| groups::picture(*id, group, px(20.), cx));
                let machine = network.machine_name(facts.worker);
                let is_known = machine.is_some();
                let machine = machine.unwrap_or("Removed node");
                let time = exact(facts.at.0, &now());
                let (picture_of_result, colour, result) = outcome(facts.outcome, cx);
                let (own, said): (Vec<_>, Vec<_>) = record.cells(network, cx).into_iter().unzip();
                let said = said.join(", ");
                let label = format!("{time} UTC, {said}, {group_name}, {machine}, {result}");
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
                let machine = div()
                    .h_flex()
                    .gap(px(7.))
                    .children(is_known.then(|| symbol_of(network, facts.worker, cx).flex_none()))
                    .child(div().truncate().child(machine.to_owned()));
                let id = match facts.node {
                    Some(node) => format!("record-{node}-{}", facts.id),
                    None => format!("record-{}", facts.id),
                };
                let row = row(cx).h(ui_appearance::row(px(42.), cx));
                let time = div().child(time);
                Self::columns(row, time, own, [group, machine, result], cx)
                    .id(ElementId::Name(id.into()))
                    .test_support()
                    .role(Role::Row)
                    .aria_label(SharedString::from(label))
                    .into_any_element()
            })
            .collect()
    }

    fn columns(row: Div, time: Div, own: Vec<Div>, last: [Div; 3], cx: &App) -> Div {
        let cell = |cell: Div, share: f32| {
            cell.flex_grow(share)
                .flex_basis(px(0.))
                .min_w_0()
                .overflow_hidden()
        };
        let own = own.into_iter().zip(R::COLUMNS);
        let own = own.map(|(own, (_, share))| cell(own, *share));
        let last = last.into_iter().zip([1.05, 0.6, 1.5]);
        let last = last.map(|(last, share)| cell(last, share));
        row.w_full()
            .child(time.w(ui_appearance::text(px(100.), cx)).flex_none())
            .children(own)
            .children(last)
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
        let picture = chosen.as_ref().map(|node| symbol_of(network, node, cx));
        let node = select("node", "Node", picture, name_of(&nodes, &chosen), cx);
        let options = nodes.iter().map(|(name, worker)| {
            let picture = worker.as_ref().map(|node| symbol_of(network, node, cx));
            (picture, name.clone(), worker.clone(), *worker == chosen)
        });
        let node = pick_pictured(node, options.collect(), move |worker, _, cx| {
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

impl<R: Recorded> Render for RecordsPage<R> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let filters = self.filters(cx);
        let filters = filters.map(|filter| {
            div()
                .w(ui_appearance::text(px(140.), cx))
                .max_w_full()
                .flex_none()
                .child(filter)
        });
        let title = |title: &'static str| div().child(title);
        let own = R::COLUMNS.iter().map(|(name, _)| title(name));
        let titles = Self::columns(
            row(cx)
                .min_h(ui_appearance::row(px(30.), cx))
                .border_t_0()
                .text_size(theme::small_text(cx))
                .text_color(colours.muted),
            title("Time, UTC"),
            own.collect(),
            ["Group", "Node", "Result"].map(title),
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
            let failure = failure.map(|failure| problem("not-read", failure, cx));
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
        let count = self.records.as_ref().map(Vec::len);
        let is_empty = count == Some(0);
        let nothing = (is_empty && self.is_whole)
            .then(|| self.nothing_to_show(cx))
            .flatten()
            .map(|text| {
                let shown = div().px(px(20.)).text_color(colours.muted).child(text);
                spoken(shown, "no-records", Role::Label, text)
            });
        let list = count.filter(|_| !is_empty).map(|count| {
            let rows = cx.processor(|this, shown, _, cx| this.rows(shown, cx));
            let table = div()
                .v_flex()
                .size_full()
                .min_w(ui_appearance::text(R::TABLE_WIDTH, cx))
                .child(titles)
                .child(
                    uniform_list(R::WORDS.list, count, rows)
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
            .child(
                header_with(R::WORDS.title, None::<Div>, cx)
                    .gap(px(10.))
                    .children(filters),
            )
            .children(notices)
            .children(nothing)
            .children(list)
    }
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
