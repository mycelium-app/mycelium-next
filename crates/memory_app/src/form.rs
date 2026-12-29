//! The dialogs: a new or changed memory, and another name for a subject.

use gpui_kit::{
    component::{
        StyledExt, WindowExt,
        input::{InputState, Textarea, TextareaState},
    },
    *,
};
use memory_protocol::{
    draft::one_line,
    memory::{Filed, MemoryId, Place},
    message::{Request, Written},
};

use crate::{
    memories::Memories,
    widgets::{
        dialog_footer, field, field_box, main_button, name_field, open_dialog, problem, select,
    },
    window::{MemoriesWindow, Page},
    words::Names,
};

pub struct MemoryForm {
    view: Entity<MemoriesWindow>,
    memories: Entity<Memories>,
    /// With what it said when the form opened. `None` is a new one.
    editing: Option<(MemoryId, Written)>,
    text: Entity<TextareaState>,
    place: Place,
    places: Vec<Place>,
    subject: Entity<InputState>,
    heading: Entity<InputState>,
    problem: Option<SharedString>,
}

impl MemoryForm {
    /// A new memory starts where the person is. `typed` is what they wrote before,
    /// if it could not be saved.
    pub fn open(
        view: &MemoriesWindow,
        editing: Option<MemoryId>,
        typed: Option<Written>,
        window: &mut Window,
        cx: &mut Context<MemoriesWindow>,
    ) {
        let memories = view.memories.clone();
        let known = memories.read(cx);
        let from = editing.or(view.selected);
        let from = from.and_then(|id| known.memory(id));
        let page = view.page(cx);
        let filed = match (from, page) {
            (Some(from), _) => from.filed.clone(),
            (None, Some(Page::Subject(place, subject))) => Filed {
                place,
                heading: String::new(),
                subject,
            },
            (None, _) => Filed {
                place: Place::EveryGroup,
                subject: String::new(),
                heading: String::new(),
            },
        };
        let editing = editing.and(from).map(|memory| {
            let before = Written {
                text: memory.text.clone(),
                filed: memory.filed.clone(),
            };
            (memory.id, before)
        });
        let text = editing.as_ref().map(|(_, before)| before.text.clone());
        let (text, filed) = match typed {
            Some(typed) => (Some(typed.text), typed.filed),
            None => (text, filed),
        };
        let mut places = view.places(cx);
        if !places.contains(&filed.place) {
            places.push(filed.place);
        }

        let title = match &editing {
            Some(_) => "Edit memory",
            None => "New memory",
        };
        let view = cx.entity();
        let form = cx.new(|cx| Self {
            view,
            memories,
            editing,
            text: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .default_value(text.unwrap_or_default())
                    .auto_grow(4, 12)
            }),
            place: filed.place,
            places,
            subject: cx.new(|cx| InputState::new(window, cx).default_value(filed.subject)),
            heading: cx.new(|cx| InputState::new(window, cx).default_value(filed.heading)),
            problem: None,
        });
        let submit = form.clone();
        let submit = move |window: &mut Window, cx: &mut App| {
            submit.update(cx, |form, cx| form.save(window, cx));
        };
        open_dialog(title, form.clone(), submit, window, cx);
        form.read(cx)
            .text
            .clone()
            .update(cx, |text, cx| text.focus(window, cx));
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.has_active_dialog(cx) {
            return;
        }

        let text = self.text.read(cx).value().to_string();
        let filed = Filed {
            place: self.place,
            subject: self.subject.read(cx).value().to_string(),
            heading: self.heading.read(cx).value().to_string(),
        };
        let (id, request) = match self.editing.clone() {
            Some((id, before)) => {
                let after = Written { text, filed };
                (id, Request::Edit { id, before, after })
            }
            None => {
                let id = MemoryId::generate();
                (id, Request::Add { id, text, filed })
            }
        };
        self.problem = self.memories.read(cx).problem(&request).map(Into::into);
        cx.notify();
        if self.problem.is_some() {
            return;
        }

        window.close_dialog(cx);
        self.view.update(cx, |view, cx| {
            view.ask(request, cx);
            view.open_in_subject(id, window, cx);
        });
    }
}

impl Render for MemoryForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let memories = self.memories.read(cx);
        let options = self.places.iter();
        let options = options.map(|place| (memories.place(*place).to_owned().into(), *place));
        let form = cx.entity();
        let group = select(
            "group",
            "Group",
            options.collect(),
            &self.place,
            move |place, _, cx| {
                form.update(cx, |form, cx| {
                    form.place = place;
                    cx.notify();
                });
            },
            cx,
        );
        let subjects = memories.subjects(self.place).into_iter();
        let subjects = subjects.map(|(name, _)| name.to_owned().into());
        let subject = self.subject.read(cx).value();
        let headings = memories.headings(self.place, &subject).into_iter();
        let headings = headings.map(|name| name.to_owned().into());
        let subject = name_field(
            "Subject",
            &self.subject,
            subjects.collect(),
            fill(&self.subject),
            cx,
        );
        let heading = name_field(
            "Heading",
            &self.heading,
            headings.collect(),
            fill(&self.heading),
            cx,
        );
        let text = field_box(cx).child(
            Textarea::new(&self.text)
                .appearance(false)
                .aria_label("What agents should know"),
        );
        let save = main_button("save", "Save", cx)
            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(field("What agents should know", text, cx))
            .child(field("Group", group, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(subject.flex_1().min_w(px(180.)))
                    .child(heading.flex_1().min_w(px(180.))),
            )
            .children(self.problem.clone().map(|text| problem(text, cx)))
            .child(dialog_footer(save, cx))
    }
}

/// Puts the name that was picked into the field.
fn fill(input: &Entity<InputState>) -> impl Fn(SharedString, &mut Window, &mut App) + use<> {
    let input = input.clone();
    move |name, window, cx| {
        input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
    }
}

pub struct RenameForm {
    view: Entity<MemoriesWindow>,
    place: Place,
    from: String,
    name: Entity<InputState>,
    problem: Option<SharedString>,
}

impl RenameForm {
    pub fn open(place: Place, from: &str, window: &mut Window, cx: &mut Context<MemoriesWindow>) {
        let view = cx.entity();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(from.to_owned()));
        let form = cx.new(|_| Self {
            view,
            place,
            from: from.to_owned(),
            name: name.clone(),
            problem: None,
        });
        let submit = form.clone();
        let submit = move |window: &mut Window, cx: &mut App| {
            submit.update(cx, |form, cx| form.save(window, cx));
        };
        open_dialog(format!("Rename {from}"), form, submit, window, cx);
        name.update(cx, |name, cx| name.focus(window, cx));
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let to = one_line(&self.name.read(cx).value());
        self.problem = move_subject(&self.view, self.place, &self.from, to, window, cx);
        cx.notify();
    }
}

impl Render for RenameForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let save = main_button("save", "Save", cx)
            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(name_field("Name", &self.name, Vec::new(), |_, _, _| {}, cx))
            .children(self.problem.clone().map(|text| problem(text, cx)))
            .child(dialog_footer(save, cx))
    }
}

pub struct JoinForm {
    view: Entity<MemoriesWindow>,
    place: Place,
    from: String,
    others: Vec<SharedString>,
    into: SharedString,
    problem: Option<SharedString>,
}

impl JoinForm {
    pub fn open(
        view: &MemoriesWindow,
        place: Place,
        from: &str,
        window: &mut Window,
        cx: &mut Context<MemoriesWindow>,
    ) {
        let subjects = view.memories.read(cx).subjects(place).into_iter();
        let others = subjects.filter(|(name, _)| *name != from);
        let others: Vec<SharedString> = others.map(|(name, _)| name.to_owned().into()).collect();
        let Some(into) = others.first().cloned() else {
            return;
        };

        let view = cx.entity();
        let form = cx.new(|_| Self {
            view,
            place,
            from: from.to_owned(),
            others,
            into,
            problem: None,
        });
        let submit = form.clone();
        let submit = move |window: &mut Window, cx: &mut App| {
            submit.update(cx, |form, cx| form.join(window, cx));
        };
        let title = format!("Join {from} with another subject");
        open_dialog(title, form, submit, window, cx);
    }

    fn join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let into = self.into.to_string();
        self.problem = move_subject(&self.view, self.place, &self.from, into, window, cx);
        cx.notify();
    }
}

impl Render for JoinForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = cx.entity();
        let others = self.others.iter();
        let into = select(
            "into",
            "Subject",
            others.map(|name| (name.clone(), name.clone())).collect(),
            &self.into,
            move |name, _, cx| {
                form.update(cx, |form, cx| {
                    form.into = name;
                    cx.notify();
                });
            },
            cx,
        );
        let join = main_button("join", "Join", cx)
            .on_click(cx.listener(|this, _, window, cx| this.join(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(field("Subject", into, cx))
            .children(self.problem.clone().map(|text| problem(text, cx)))
            .child(dialog_footer(join, cx))
    }
}

/// Gives a subject this name, closes the dialog and shows it, or returns why not.
fn move_subject(
    view: &Entity<MemoriesWindow>,
    place: Place,
    from: &str,
    to: String,
    window: &mut Window,
    cx: &mut App,
) -> Option<SharedString> {
    if !window.has_active_dialog(cx) {
        return None;
    }

    let request = Request::RenameSubject {
        place,
        from: from.to_owned(),
        to: to.clone(),
    };
    let problem = view.read(cx).memories.read(cx).problem(&request);
    if let Some(problem) = problem {
        return Some(problem.into());
    }

    window.close_dialog(cx);
    view.update(cx, |view, cx| {
        view.ask(request, cx);
        view.show(Page::Subject(place, to), window, cx);
    });
    None
}
