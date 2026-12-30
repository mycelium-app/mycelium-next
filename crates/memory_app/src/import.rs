//! The dialog that takes memories over from Mycelium.

use std::{collections::BTreeMap, rc::Rc};

use gpui_kit::{
    component::{StyledExt, WindowExt, button::Button, input::InputState},
    *,
};
use memory_protocol::{
    contract::FromMycelium,
    draft::{checked_text, is_replaced, known, same},
    memory::Place,
    message::{Imported, Request},
};
use runtime_protocol::id::Timestamp;
use tokio::sync::mpsc;
use ui_appearance::{
    FormDialog, WIDE_DIALOG, busy, dialog_footer, footer, main_button, palette, pick, problem,
    quiet_button, row, select, text, text_field,
};

use crate::{
    memories::Memories,
    mycelium::{Exported, ExportedGroup, Read, Step},
    window::MemoriesWindow,
    words::Names,
};

/// Signs in at an address, for a computer with this name.
pub type ReadMycelium = Rc<dyn Fn(String, String) -> mpsc::UnboundedReceiver<Step>>;

/// In one request, which has to fit a message of 1 MiB.
const MOST_MEMORIES: usize = 100;
const MOST_BYTES: usize = 200 * 1024;
const COUNT: Pixels = px(72.);
const TO: Pixels = px(144.);
const LONGEST_LIST: Pixels = px(340.);

pub struct ImportForm {
    view: Entity<MemoriesWindow>,
    memories: Entity<Memories>,
    read: ReadMycelium,
    address: Entity<InputState>,
    stage: Stage,
    problem: Option<SharedString>,
    /// Dropping it ends the sign-in.
    signing_in: Option<Task<()>>,
}

enum Stage {
    Address,
    Starting,
    Approve(String),
    Choose {
        sources: Vec<Source>,
        /// Why others stay in Mycelium, for the person to read.
        staying: Vec<String>,
    },
}

/// Who may read a memory in Mycelium.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Readers {
    Everyone,
    Groups(Vec<ExportedGroup>),
    /// Its group was deleted.
    Nobody,
}

/// Memories that go to the same place.
struct Source {
    readers: Readers,
    memories: Vec<Exported>,
    /// `None` leaves them in Mycelium.
    to: Option<Place>,
}

impl Source {
    fn name(&self) -> String {
        match &self.readers {
            Readers::Everyone => "Global".to_owned(),
            Readers::Groups(groups) => {
                let names: Vec<&str> = groups.iter().map(|group| group.name.as_str()).collect();
                names.join(", ")
            }
            Readers::Nobody => "No group".to_owned(),
        }
    }
}

impl ImportForm {
    pub fn open(
        view: &MemoriesWindow,
        read: ReadMycelium,
        window: &mut Window,
        cx: &mut Context<MemoriesWindow>,
    ) {
        let memories = view.memories.clone();
        let view = cx.entity();
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://mycelium.example.com"));
        let form = cx.new(|_| Self {
            view,
            memories,
            read,
            address,
            stage: Stage::Address,
            problem: None,
            signing_in: None,
        });
        let submit = form.clone();
        let submit = move |window: &mut Window, cx: &mut App| {
            submit.update(cx, |form, cx| match form.stage {
                Stage::Address => form.sign_in(cx),
                Stage::Choose { .. } => form.import(window, cx),
                Stage::Starting | Stage::Approve(_) => {}
            });
        };
        let dialog = FormDialog::new("Import from Mycelium").width(WIDE_DIALOG);
        dialog.open(form, submit, window, cx);
    }

    fn sign_in(&mut self, cx: &mut Context<Self>) {
        let address = self.address.read(cx).value().to_string();
        let computer = self.memories.read(cx).computer().to_owned();
        let mut steps = (self.read)(address, computer);
        self.stage = Stage::Starting;
        self.problem = None;
        self.signing_in = Some(cx.spawn(async move |this, cx| {
            while let Some(step) = steps.recv().await {
                let taken = this.update(cx, |this, cx| this.take(step, cx));
                if taken.is_err() {
                    return;
                }
            }
        }));
        cx.notify();
    }

    fn take(&mut self, step: Step, cx: &mut Context<Self>) {
        match step {
            Step::Approve(address) => {
                cx.open_url(&address);
                self.stage = Stage::Approve(address);
            }
            Step::Read(read) => self.stage = choose(read, self.memories.read(cx)),
            Step::Failed(message) => {
                self.stage = Stage::Address;
                self.problem = Some(message.into());
            }
        }

        cx.notify();
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Stage::Choose { sources, .. } = &self.stage else {
            return;
        };
        if !window.has_active_dialog(cx) {
            return;
        }

        let imported = sources
            .iter()
            .filter_map(|source| Some((source, source.to?)));
        let imported = imported.flat_map(|(source, place)| {
            let memories = source.memories.iter();
            memories.map(move |memory| take_over(memory, place))
        });
        let requests = requests(imported);
        let memories = self.memories.read(cx);
        self.problem = match requests.is_empty() {
            true => Some("Choose where the memories of at least one group go".into()),
            false => {
                let mut requests = requests.iter();
                let problem = requests.find_map(|request| memories.problem(request));
                problem.map(Into::into)
            }
        };
        cx.notify();
        if self.problem.is_some() {
            return;
        }

        window.close_dialog(cx);
        self.view.update(cx, |view, cx| {
            for request in requests {
                view.ask(request, cx);
            }
        });
    }

    fn sign_in_page(&self, cx: &Context<Self>) -> Div {
        let is_starting = matches!(self.stage, Stage::Starting);
        let sign_in = busy(main_button("sign-in", "Sign in", cx), is_starting).on_click(
            cx.listener(|this, _, _, cx| {
                if matches!(this.stage, Stage::Address) {
                    this.sign_in(cx);
                }
            }),
        );
        div()
            .v_flex()
            .gap(px(14.))
            .child(text_field(
                "Mycelium address",
                &self.address,
                self.problem.as_ref(),
                cx,
            ))
            .child(dialog_footer(sign_in, cx))
    }

    fn choose_page(&self, sources: &[Source], staying: &[String], cx: &Context<Self>) -> Div {
        let staying = staying.iter().enumerate();
        let staying = staying.map(|(at, text)| {
            status(
                ElementId::Name(format!("staying-{at}").into()),
                text.clone(),
                cx,
            )
        });
        if sources.is_empty() {
            let close =
                main_button("close", "Close", cx).on_click(|_, window, cx| window.close_dialog(cx));
            return div()
                .v_flex()
                .gap(px(14.))
                .child(status("nothing-new", "There is nothing new to import.", cx))
                .children(staying)
                .child(footer().mt(px(2.)).child(close));
        }

        let muted = palette(cx).muted;
        let columns = |from: AnyElement, count: AnyElement, to: AnyElement| {
            div()
                .h_flex()
                .flex_none()
                .gap_3()
                .min_h(row(px(44.), cx))
                .child(div().flex_1().min_w_0().truncate().child(from))
                .child(div().w(text(COUNT, cx)).flex_none().child(count))
                .child(div().w(text(TO, cx)).flex_none().child(to))
        };
        let head = columns(
            "From".into_any_element(),
            "Memories".into_any_element(),
            "To".into_any_element(),
        );
        let head = head.text_size(text(px(12.5), cx)).text_color(muted);
        let rows = sources.iter().enumerate().map(|(at, source)| {
            columns(
                source.name().into_any_element(),
                source.memories.len().to_string().into_any_element(),
                self.destination(at, source, cx),
            )
        });
        let chosen = sources.iter().filter(|source| source.to.is_some());
        let count: usize = chosen.map(|source| source.memories.len()).sum();
        let import = main_button("import", format!("Import {count}"), cx)
            .on_click(cx.listener(|this, _, window, cx| this.import(window, cx)));
        let note = "Memory keeper then sorts them by subject. Nothing changes in Mycelium.";
        div()
            .v_flex()
            .gap(px(14.))
            .child(
                div()
                    .id("sources")
                    .v_flex()
                    .max_h(LONGEST_LIST)
                    .overflow_y_scroll()
                    .child(head)
                    .children(rows),
            )
            .child(
                div()
                    .text_size(text(px(13.), cx))
                    .text_color(palette(cx).soft)
                    .child(note),
            )
            .children(staying)
            .children(
                self.problem
                    .clone()
                    .map(|text| problem("sources", text, cx)),
            )
            .child(dialog_footer(import, cx))
    }

    fn destination(&self, at: usize, source: &Source, cx: &Context<Self>) -> AnyElement {
        let memories = self.memories.read(cx);
        let groups = memories.groups().map(|(id, _)| Place::Group(*id));
        let places = [Place::EveryGroup].into_iter().chain(groups);
        let places = places.map(|place| (memories.place(place).to_owned().into(), Some(place)));
        let nowhere = std::iter::once((SharedString::from("Do not import"), None));
        let chosen = source.to;
        let options: Vec<(SharedString, Option<Place>, bool)> = places
            .chain(nowhere)
            .map(|(name, place)| (name, place, place == chosen))
            .collect();
        let named = options.iter().find(|(_, _, is_chosen)| *is_chosen);
        let shown = named.map(|(name, ..)| name.clone()).unwrap_or_default();
        let form = cx.entity();
        let list = select(
            ElementId::Name(format!("to-{at}").into()),
            format!("Import {} to", source.name()),
            None,
            shown,
            cx,
        );
        pick(list, options, move |to, _, cx| {
            form.update(cx, |form, cx| {
                if let Stage::Choose { sources, .. } = &mut form.stage {
                    sources[at].to = to;
                }

                form.problem = None;
                cx.notify();
            });
        })
        .into_any_element()
    }
}

impl Render for ImportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.stage {
            Stage::Address | Stage::Starting => self.sign_in_page(cx),
            Stage::Approve(address) => div()
                .v_flex()
                .gap(px(14.))
                .child(status("approve", "Approve the import in your browser.", cx))
                .child(dialog_footer(open_again(address.clone(), cx), cx)),
            Stage::Choose { sources, staying } => self.choose_page(sources, staying, cx),
        }
    }
}

fn open_again(address: String, cx: &App) -> Button {
    quiet_button("open-again", "Open the browser again", cx)
        .on_click(move |_, _, cx| cx.open_url(&address))
}

fn status(id: impl Into<ElementId>, text: impl Into<SharedString>, cx: &App) -> AnyElement {
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Status)
        .aria_label(text.clone())
        .text_color(palette(cx).soft)
        .child(text)
        .into_any_element()
}

/// What is not here yet or has a newer text, by who may read it in Mycelium.
fn choose(read: Read, memories: &Memories) -> Stage {
    let here = &memories.everything().memories;
    let mut too_long = 0;
    let mut sources: BTreeMap<Readers, Vec<Exported>> = BTreeMap::new();
    for memory in read.memories {
        let found = known(here.values(), memory.id);
        let updated = Some(timestamp(memory.updated_at));
        if found.is_some_and(|found| !is_replaced(found, &memory.text, updated)) {
            continue;
        }

        if checked_text(&memory.text).is_err() {
            too_long += 1;
            continue;
        }

        let mut groups = memory.groups.clone();
        groups.sort_by_cached_key(|group| (group.name.to_lowercase(), group.id));
        let readers = match (memory.global, groups.is_empty()) {
            (true, _) => Readers::Everyone,
            (false, false) => Readers::Groups(groups),
            (false, true) => Readers::Nobody,
        };
        sources.entry(readers).or_default().push(memory);
    }

    let sources = sources.into_iter().map(|(readers, from)| {
        let to = match &readers {
            Readers::Everyone => Some(Place::EveryGroup),
            Readers::Groups(groups) if groups.len() == 1 => same_group(&groups[0], memories),
            Readers::Groups(_) | Readers::Nobody => None,
        };
        Source {
            readers,
            memories: from,
            to,
        }
    });
    let staying = [
        (
            read.staying,
            "in Mycelium, because only private or zero data retention models may read",
        ),
        (
            too_long,
            "in Mycelium, because a memory here can have at most 4,000 characters. Shorten",
        ),
    ];
    let staying = staying.into_iter().filter(|(count, _)| *count > 0);
    let staying = staying.map(|(count, why)| match count {
        1 => format!("1 memory stays {why} it."),
        _ => format!("{count} memories stay {why} them."),
    });
    Stage::Choose {
        sources: sources.collect(),
        staying: staying.collect(),
    }
}

/// An imported chat keeps the ID of its group, so that one counts first.
fn same_group(group: &ExportedGroup, memories: &Memories) -> Option<Place> {
    let by_id = memories.groups().find(|(id, _)| *id == group.id);
    let by_name = || {
        let mut groups = memories.groups();
        groups.find(|(_, known)| same(&known.name, &group.name))
    };
    by_id.or_else(by_name).map(|(id, _)| Place::Group(*id))
}

fn take_over(memory: &Exported, place: Place) -> Imported {
    let memory = FromMycelium {
        original: memory.id,
        text: memory.text.clone(),
        place,
        project: memory.project.clone(),
        chat: memory.author.chat_id,
        created_at: timestamp(memory.created_at),
        updated_at: timestamp(memory.updated_at),
    };
    memory.into()
}

fn timestamp(time: jiff::Timestamp) -> Timestamp {
    Timestamp(time.as_millisecond().try_into().unwrap_or_default())
}

fn requests(imported: impl Iterator<Item = Imported>) -> Vec<Request> {
    let mut parts: Vec<Vec<Imported>> = Vec::new();
    let mut bytes = 0;
    for memory in imported {
        let more = memory.text.len();
        let last = parts.last_mut();
        let last = last.filter(|part| part.len() < MOST_MEMORIES && bytes + more <= MOST_BYTES);
        match last {
            Some(part) => {
                part.push(memory);
                bytes += more;
            }
            None => {
                parts.push(vec![memory]);
                bytes = more;
            }
        }
    }

    let parts = parts.into_iter();
    parts.map(|memories| Request::Import { memories }).collect()
}
