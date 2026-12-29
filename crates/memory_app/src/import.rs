//! The dialog that takes memories over from Mycelium.

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use gpui_kit::{
    component::{
        StyledExt, WindowExt,
        button::Button,
        input::{Input, InputState},
    },
    *,
};
use memory_protocol::{
    draft::{checked_name, checked_text, same},
    memory::{By, Filed, Learned, MemoryId, Place},
    message::{Imported, Request},
};
use runtime_protocol::id::{ChatId, Timestamp};
use tokio::sync::mpsc;
use ui_appearance::{palette, row, text};

use crate::{
    memories::Memories,
    mycelium::{Exported, ExportedGroup, Read, Step},
    widgets::{dialog_footer, field, field_box, main_button, open_dialog, problem, quiet, select},
    window::MemoriesWindow,
    words::Names,
};

/// Signs in at an address, for a computer with this name.
pub type ReadMycelium = Rc<dyn Fn(String, String) -> mpsc::UnboundedReceiver<Step>>;

const HEADING: &str = "Not sorted yet";
const NO_PROJECT: &str = "From Mycelium";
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
            address: address.clone(),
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
        open_dialog("Import from Mycelium", form, submit, window, cx);
        address.update(cx, |address, cx| address.focus(window, cx));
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
        let address = field_box(cx).h_flex().h(row(px(34.), cx)).child(
            Input::new(&self.address)
                .appearance(false)
                .aria_label("Mycelium address"),
        );
        let is_starting = matches!(self.stage, Stage::Starting);
        let sign_in = main_button("sign-in", "Sign in", cx)
            .loading(is_starting)
            .on_click(cx.listener(|this, _, _, cx| {
                if matches!(this.stage, Stage::Address) {
                    this.sign_in(cx);
                }
            }));
        div()
            .v_flex()
            .gap(px(14.))
            .child(field("Mycelium address", address, cx))
            .children(self.problem.clone().map(|text| problem(text, cx)))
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
                .child(div().h_flex().justify_end().child(close));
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
            .children(self.problem.clone().map(|text| problem(text, cx)))
            .child(dialog_footer(import, cx))
    }

    fn destination(&self, at: usize, source: &Source, cx: &Context<Self>) -> AnyElement {
        let memories = self.memories.read(cx);
        let groups = memories.groups().map(|(id, _)| Place::Group(*id));
        let places = [Place::EveryGroup].into_iter().chain(groups);
        let options = places.map(|place| (memories.place(place).to_owned().into(), Some(place)));
        let options = options.chain([("Do not import".into(), None)]);
        let form = cx.entity();
        select(
            ElementId::Name(format!("to-{at}").into()),
            format!("Import {} to", source.name()),
            options.collect(),
            &source.to,
            move |to, _, cx| {
                form.update(cx, |form, cx| {
                    if let Stage::Choose { sources, .. } = &mut form.stage {
                        sources[at].to = to;
                    }

                    form.problem = None;
                    cx.notify();
                });
            },
            cx,
        )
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
    quiet("open-again", "Open the browser again", cx)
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

/// What is not here yet, by who may read it in Mycelium.
fn choose(read: Read, memories: &Memories) -> Stage {
    let known = memories.everything().memories.values();
    let known: BTreeSet<MemoryId> = known.filter_map(|known| known.imported).collect();
    let mut too_long = 0;
    let mut sources: BTreeMap<Readers, Vec<Exported>> = BTreeMap::new();
    for memory in read.memories {
        if known.contains(&memory.id) {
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

/// The chat of an agent that Mycelium no longer knows gets an ID that belongs to
/// none, and so reads as one that is gone.
fn take_over(memory: &Exported, place: Place) -> Imported {
    let project = memory.project.as_deref();
    let subject = project.and_then(|project| checked_name(project, "").ok());
    let chat = memory.author.chat_id.unwrap_or_else(ChatId::generate);
    let at = memory.created_at.as_millisecond();
    Imported {
        id: MemoryId::generate(),
        original: memory.id,
        text: memory.text.clone(),
        filed: Filed {
            place,
            subject: subject.unwrap_or_else(|| NO_PROJECT.to_owned()),
            heading: HEADING.to_owned(),
        },
        learned: Learned {
            at: Timestamp(at.try_into().unwrap_or_default()),
            by: By::Agent(chat),
            said_by_person: false,
        },
    }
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
