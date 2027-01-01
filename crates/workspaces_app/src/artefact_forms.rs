//! The dialogs that name an artefact, a page or a collection, and that choose where
//! one goes.

use artefacts_client::{Place, Target};
use gpui_kit::{
    component::{StyledExt, WindowExt, input::InputState},
    *,
};
use ui_appearance::{FormDialog, dialog_footer, field};
use uuid::Uuid;

use crate::{
    artefacts::Request,
    controls::{main_button, select, text_field},
    icons::{self, icon},
    menu::pick,
    shelf::{AnotherPerson, Forgotten, Shelf},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Named {
    NewCollection,
    Known(Target),
}

struct NameForm {
    shelf: Entity<Shelf>,
    named: Named,
    name: Entity<InputState>,
    name_problem: Option<SharedString>,
}

pub fn open_name(shelf: Entity<Shelf>, named: Named, window: &mut Window, cx: &mut App) {
    let (title, known) = match named {
        Named::NewCollection => ("New collection", String::new()),
        Named::Known(target) => {
            let Some(entry) = shelf.read(cx).library().entry(target) else {
                return;
            };
            ("Rename", entry.title)
        }
    };
    let name = cx.new(|cx| InputState::new(window, cx).default_value(known));
    let view = cx.new(|cx| {
        cx.subscribe_in(&shelf, window, |_, _, _: &AnotherPerson, window, cx| {
            window.close_dialog(cx);
        })
        .detach();
        NameForm {
            shelf,
            named,
            name,
            name_problem: None,
        }
    });
    let submit = view.clone();
    FormDialog::new(title).open(
        view,
        move |window, cx| submit.update(cx, |form, cx| form.submit(window, cx)),
        window,
        cx,
    );
}

impl NameForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.has_active_dialog(cx) {
            return;
        }

        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.name_problem = Some(match self.named {
                Named::NewCollection => "Enter a name".into(),
                Named::Known(_) => "Enter a title".into(),
            });
            self.name.update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
            return;
        }

        let request = match self.named {
            Named::NewCollection => Request::NewCollection { name },
            Named::Known(target) => Request::Rename {
                target,
                title: name,
            },
        };
        self.shelf.update(cx, |shelf, cx| shelf.act(request, cx));
        window.close_dialog(cx);
    }
}

impl Render for NameForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (label, action) = match self.named {
            Named::NewCollection => ("Name", "Create"),
            Named::Known(_) => ("Title", "Rename"),
        };
        div()
            .v_flex()
            .gap(px(14.))
            .child(text_field(
                label,
                &self.name,
                self.name_problem.as_ref(),
                cx,
            ))
            .child(dialog_footer(
                main_button("save-name", action, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                cx,
            ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Placed {
    NewPage,
    Known(Target),
}

struct PlaceForm {
    shelf: Entity<Shelf>,
    placed: Placed,
    /// `None` for an artefact in no collection.
    collection: Option<Uuid>,
    parent: Option<Uuid>,
}

/// Asks where a new page goes, or where to move one that there is.
pub fn open_place(shelf: Entity<Shelf>, placed: Placed, window: &mut Window, cx: &mut App) {
    let library = shelf.read(cx).library();
    let (title, collection, parent) = match placed {
        Placed::NewPage => {
            let first = library.own_collections().next();
            ("New page".to_owned(), first.map(|first| first.id), None)
        }
        Placed::Known(target) => {
            let Some(entry) = library.entry(target) else {
                return;
            };
            let collection = library.collection_of(target).map(|known| known.id);
            let parent = match target {
                Target::Page(page) => library.page(page).and_then(|page| page.parent_id),
                Target::Artefact(_) => None,
            };
            (format!("Move {}", entry.title), collection, parent)
        }
    };
    let view = cx.new(|cx: &mut Context<PlaceForm>| {
        cx.observe(&shelf, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&shelf, window, |_, _, _: &Forgotten, window, cx| {
            window.close_dialog(cx);
        })
        .detach();
        PlaceForm {
            shelf,
            placed,
            collection,
            parent,
        }
    });
    let submit = view.clone();
    FormDialog::new(title).open(
        view,
        move |window, cx| submit.update(cx, |form, cx| form.submit(window, cx)),
        window,
        cx,
    );
}

impl PlaceForm {
    fn page(&self) -> Option<Uuid> {
        match self.placed {
            Placed::Known(Target::Page(page)) => Some(page),
            Placed::NewPage | Placed::Known(Target::Artefact(_)) => None,
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.has_active_dialog(cx) {
            return;
        }

        let place = self.collection.map(|collection_id| Place {
            collection_id,
            parent_id: self.parent,
        });
        let request = match (self.placed, place) {
            (Placed::NewPage, Some(place)) => Request::NewPage(place),
            (Placed::Known(Target::Page(page)), Some(place)) => Request::MovePage { page, place },
            (Placed::Known(Target::Artefact(artefact)), _) => Request::MoveArtefact {
                artefact,
                collection: self.collection,
            },
            (Placed::NewPage | Placed::Known(Target::Page(_)), None) => return,
        };
        self.shelf.update(cx, |shelf, cx| shelf.act(request, cx));
        window.close_dialog(cx);
    }

    fn collections(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let library = self.shelf.read(cx).library();
        let mut options: Vec<(SharedString, Option<Uuid>)> = library
            .own_collections()
            .map(|collection| (collection.name.clone().into(), Some(collection.id)))
            .collect();
        if matches!(self.placed, Placed::Known(Target::Artefact(_))) {
            options.insert(0, ("No collection".into(), None));
        }

        let name = chosen_name(&options, self.collection, "Choose a collection");
        let button = select(
            "collection",
            "Collection",
            Some(icon(icons::FOLDER)),
            name,
            cx,
        );
        let this = cx.entity();
        let chosen = self.collection;
        let options: Vec<(SharedString, Option<Uuid>, bool)> = options
            .into_iter()
            .map(|(name, id)| (name, id, id == chosen))
            .collect();
        pick("Collection", button, options, move |collection, _, cx| {
            this.update(cx, |this, cx| {
                this.collection = collection;
                this.parent = None;
                cx.notify();
            });
        })
    }

    /// `None` where a page can only go at the top.
    fn parents(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if matches!(self.placed, Placed::Known(Target::Artefact(_))) {
            return None;
        }

        let library = self.shelf.read(cx).library();
        let parents = library.parents_in(self.collection?, self.page());
        if parents.is_empty() {
            return None;
        }

        let mut path: Vec<&str> = Vec::new();
        let mut options: Vec<(SharedString, Option<Uuid>)> =
            vec![("Top of the collection".into(), None)];
        for (depth, page) in parents {
            path.truncate(depth);
            path.push(&page.title);
            options.push((path.join(" / ").into(), Some(page.id)));
        }

        let name = chosen_name(&options, self.parent, "Top of the collection");
        let button = select("inside", "Inside", Some(icon(icons::FILE)), name, cx);
        let this = cx.entity();
        let chosen = self.parent;
        let options: Vec<(SharedString, Option<Uuid>, bool)> = options
            .into_iter()
            .map(|(name, id)| (name, id, id == chosen))
            .collect();
        Some(pick("Inside", button, options, move |parent, _, cx| {
            this.update(cx, |this, cx| {
                this.parent = parent;
                cx.notify();
            });
        }))
    }
}

fn chosen_name(
    options: &[(SharedString, Option<Uuid>)],
    chosen: Option<Uuid>,
    none: &'static str,
) -> SharedString {
    let option = options.iter().find(|(_, id)| *id == chosen);
    option.map_or_else(|| none.into(), |(name, _)| name.clone())
}

impl Render for PlaceForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let action = match self.placed {
            Placed::NewPage => "Create",
            Placed::Known(_) => "Move",
        };
        let collections = self.collections(cx);
        let parents = self.parents(cx);
        div()
            .v_flex()
            .gap(px(14.))
            .child(field("Collection", collections, cx))
            .children(parents.map(|parents| field("Inside", parents, cx)))
            .child(dialog_footer(
                main_button("save-place", action, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                cx,
            ))
    }
}
