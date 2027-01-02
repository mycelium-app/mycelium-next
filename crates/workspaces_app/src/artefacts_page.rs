//! The page with everything in Mycelium Artefacts, and the one that says why it
//! cannot be used.

use std::{collections::HashSet, io::Write, path::Path};

use artefacts_client::{Collection, Content, Kind, Place, Target};
use gpui_kit::{
    base::ObservedElement,
    component::{
        Icon, StyledExt, TitleBar, WindowExt,
        dialog::DialogId,
        input::{Input, InputEvent, InputState},
    },
    prelude::FluentBuilder,
    *,
};
use ui_appearance::{confirm, group_symbol, palette, problem, typing_edge};
use ui_artefacts::{
    draw::{Shown, kind_icon},
    library::{BranchOf, Entry, Filter},
};
use ui_chat::touch;
use uuid::Uuid;

use crate::{
    artefact_forms::{Named, Placed, open_name, open_place},
    artefacts::Request,
    controls::{icon_button, list_entry, main_button, quiet_button, row, text},
    files::downloads,
    git_panel::waiting,
    header::show_artefacts_failure,
    icons::{self, icon},
    menu::{Choice, Menu, MenuButton},
    reach::Reach,
    reader::{Below, Reader, artefact_line, edited},
    sharing::open_sharing,
    shelf::{AnotherPerson, Forgotten, Made, Notice, Shelf, Status},
    sidebar::{page_width, show_button},
    widgets::{PAGE_WIDTH, entry as item, heading, note, one_line, page, title, title_bar},
    window::WorkspacesWindow,
};

const LIST_WIDTH: Pixels = px(270.);
const TEXT_WIDTH: Pixels = px(640.);
/// The list and a page fit beside each other.
const FITS_LIST: Pixels = px(720.);
/// What a person can start here, besides a page.
const NEW: [(&str, Kind); 10] = [
    ("Design", Kind::Design),
    ("Web page", Kind::Page),
    ("Markdown", Kind::Markdown),
    ("Drawing", Kind::Drawing),
    ("Typst", Kind::Typst),
    ("Document", Kind::Doc),
    ("Slides", Kind::Slides),
    ("Dashboard", Kind::Dashboard),
    ("Motion", Kind::Motion),
    ("Design system", Kind::DesignSystem),
];
const UNTITLED: &str = "Untitled";

enum Showing {
    List(Filter),
    One(Entity<Reader>),
}

/// The person goes back to where they came from.
pub struct LeaveArtefacts;

impl EventEmitter<LeaveArtefacts> for ArtefactsPage {}

pub struct ArtefactsPage {
    reach: Reach,
    shelf: Entity<Shelf>,
    showing: Showing,
    /// The collections and pages whose pages are listed.
    open: HashSet<Uuid>,
    search: Entity<InputState>,
    /// Shows the list where there is no room for both.
    is_at_list: bool,
    /// Asks whether something is to be deleted.
    deleting: Option<DialogId>,
}

impl ArtefactsPage {
    pub fn new(
        reach: Reach,
        shelf: Entity<Shelf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        cx.subscribe(&search, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                if matches!(this.showing, Showing::One(_)) {
                    this.showing = Showing::List(Filter::All);
                }

                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                this.is_at_list = false;
                cx.notify();
            }
            _ => {}
        })
        .detach();
        cx.observe(&shelf, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&shelf, window, |this, _, made: &Made, window, cx| {
            this.open(made.0, window, cx);
        })
        .detach();
        cx.subscribe_in(&shelf, window, |this, _, _: &Forgotten, window, cx| {
            if let Some(deleting) = this.deleting.take() {
                window.close_dialog_by_id(deleting, cx);
            }
        })
        .detach();
        cx.subscribe_in(&shelf, window, |this, _, _: &AnotherPerson, window, cx| {
            this.search
                .update(cx, |search, cx| search.set_value("", window, cx));
        })
        .detach();
        Self {
            reach,
            shelf,
            showing: Showing::List(Filter::All),
            open: HashSet::new(),
            search,
            is_at_list: true,
            deleting: None,
        }
    }

    fn open(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let (reach, shelf) = (self.reach.clone(), self.shelf.clone());
        let reader = cx.new(|cx| Reader::new(reach, shelf, target, window, cx));
        cx.observe(&reader, |_, _, cx| cx.notify()).detach();
        self.showing = Showing::One(reader);
        self.is_at_list = false;
        cx.notify();
    }

    fn list(&mut self, filter: Filter, window: &mut Window, cx: &mut Context<Self>) {
        self.showing = Showing::List(filter);
        self.is_at_list = false;
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        cx.notify();
    }

    fn away(&self, notice: Notice, cx: &mut Context<Self>) -> AnyElement {
        let soft = palette(cx).soft;
        let sentence = notice
            .sentence
            .map(|sentence| note("artefacts-sentence", sentence).text_color(soft));
        let button = notice.button.map(|button| {
            main_button("artefacts-notice", button.label(), cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.shelf.update(cx, |shelf, cx| shelf.press(&button, cx));
                },
            ))
        });
        div()
            .v_flex()
            .size_full()
            .child(Self::bar(cx))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(20.))
                    .child(
                        div()
                            .v_flex()
                            .w_full()
                            .max_w(px(440.))
                            .gap(px(16.))
                            .child(title(notice.title, px(20.), cx))
                            .children(sentence)
                            .children(button.map(|button| div().flex().child(button))),
                    ),
            )
            .into_any_element()
    }

    /// Above a page that is not there. On a phone it has the way back.
    fn bar(cx: &mut Context<Self>) -> AnyElement {
        if touch::is_on(cx) {
            return Self::list_header(cx).into_any_element();
        }

        WorkspacesWindow::title_bar(div(), cx).into_any_element()
    }

    /// Above a page. `is_alone` if the list is not beside it.
    fn page_bar(content: impl IntoElement, is_alone: bool, cx: &App) -> TitleBar {
        if is_alone {
            WorkspacesWindow::title_bar(content, cx)
        } else {
            title_bar(content, px(24.), palette(cx).background, cx)
        }
    }

    fn list_header(cx: &mut Context<Self>) -> Div {
        let leave = cx.listener(|_, _, _, cx| cx.emit(LeaveArtefacts));
        let back = touch::round_button("leave-artefacts", icons::LEFT, "Back");
        touch::header(Some(back.on_click(leave)), "Artefacts".into(), None, cx)
    }

    fn sidebar(&self, is_alone: bool, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let filters = [
            ("All artefacts", Filter::All, icons::ARTEFACTS),
            ("Yours", Filter::Yours, icons::PERSON),
            ("Public", Filter::Public, icons::PUBLIC),
        ];
        let is_searching = !self.search.read(cx).value().trim().is_empty();
        let filters = filters.map(|(name, filter, picture)| {
            let is_shown = matches!(self.showing, Showing::List(shown) if shown == filter);
            self.line(name, name, is_shown && !is_searching, px(8.), cx)
                .child(icon(picture).size_4().flex_none().text_color(colours.muted))
                .child(one_line(name))
                .on_click(cx.listener(move |this, _, window, cx| this.list(filter, window, cx)))
        });
        let is_touch = touch::is_on(cx);
        let is_typing = self.search.focus_handle(cx).is_focused(window);
        let search = div()
            .h_flex()
            .flex_none()
            .min_h(row(px(34.), cx))
            .pl(px(10.))
            .rounded(px(if is_touch { 24. } else { 8. }))
            .bg(colours.raised)
            .child(
                icon(icons::SEARCH)
                    .size_4()
                    .flex_none()
                    .text_color(colours.muted),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search)
                        .appearance(false)
                        .aria_label("Search artefacts and pages"),
                ),
            );
        div()
            .id("artefacts-list")
            .role(Role::Navigation)
            .aria_label("Artefacts")
            .v_flex()
            .h_full()
            .when(!is_touch, |this| this.bg(colours.side))
            .map(|this| {
                if is_alone {
                    this.flex_1().min_w_0()
                } else {
                    this.w(LIST_WIDTH).flex_none()
                }
            })
            .child(if is_touch {
                Self::list_header(cx)
                    .child(self.new_button(cx))
                    .into_any_element()
            } else {
                let show = show_button(cx);
                TitleBar::new()
                    .window_controls(is_alone)
                    .h(px(54.))
                    .pl(px(if show.is_some() { 12. } else { 16. }))
                    .border_b_0()
                    .bg(colours.side)
                    .children(show.map(|show| show.mr_2()))
                    .child(
                        div()
                            .flex_1()
                            .text_size(text(px(15.), cx))
                            .font_semibold()
                            .child("Artefacts"),
                    )
                    .child(self.new_button(cx))
                    .into_any_element()
            })
            .child(
                div()
                    .id("artefacts-rows")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .pb_3()
                    .child(if is_touch {
                        search
                    } else {
                        typing_edge(search, is_typing, false, cx)
                    })
                    .child(heading("Artefacts", cx).px_2().pt(px(14.)).pb(px(5.)))
                    .children(filters)
                    .child(heading("Pages", cx).px_2().pt(px(14.)).pb(px(5.)))
                    .children(self.tree(cx)),
            )
            .into_any_element()
    }

    /// A line of the sidebar.
    fn line(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        is_shown: bool,
        indent: Pixels,
        cx: &App,
    ) -> ObservedElement<Stateful<Div>> {
        let id: SharedString = id.into();
        list_entry(ElementId::Name(id), label, is_shown, cx)
            .when(is_shown, StyledExt::font_semibold)
            .w_full()
            .gap(px(9.))
            .pl(indent)
            .text_size(text(px(13.5), cx))
    }

    fn tree(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let colours = *palette(cx);
        let shown = match &self.showing {
            Showing::One(reader) => Some(reader.read(cx).target()),
            Showing::List(_) => None,
        };
        let library = self.shelf.read(cx).library();
        let branches = library.tree(&self.open).into_iter();
        let lines = branches.map(|branch| {
            let depth = u8::try_from(branch.depth).unwrap_or(u8::MAX);
            let indent = px(8. + 16. * f32::from(depth));
            let (id, name, page) = match branch.of {
                BranchOf::Collection(collection) => (collection.id, &collection.name, None),
                BranchOf::Page(page) => (page.id, &page.title, Some(Target::Page(page.id))),
            };
            let symbol = match branch.of {
                BranchOf::Collection(collection) => {
                    Some(collection_symbol(collection, cx).size_4().flex_none())
                }
                BranchOf::Page(_) => None,
            };
            let is_open = branch.is_open;
            let arrow = is_open.map(|is_open| {
                let picture = if is_open { icons::DOWN } else { icons::RIGHT };
                icon(picture).size(px(13.)).text_color(colours.muted)
            });
            self.line(
                format!("branch-{id}"),
                name.clone(),
                page.is_some() && page == shown,
                indent,
                cx,
            )
            .when_some(is_open, |this, is_open| this.aria_expanded(is_open))
            .gap(px(7.))
            .child(div().w(px(13.)).flex_none().children(arrow))
            .children(symbol)
            .child(one_line(name.clone()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.press(id, page, is_open, window, cx);
            }))
            .into_any_element()
        });
        lines.collect()
    }

    /// Opens a page with the pages below it. The one that is open, or a collection,
    /// only shows or hides what is below it.
    fn press(
        &mut self,
        id: Uuid,
        page: Option<Target>,
        is_open: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_shown = match &self.showing {
            Showing::One(reader) => page == Some(reader.read(cx).target()),
            Showing::List(_) => false,
        };
        let only_folds = page.is_none() || is_shown;
        match is_open {
            Some(true) if only_folds => {
                self.open.remove(&id);
            }
            Some(_) => {
                self.open.insert(id);
            }
            None => {}
        }

        match page {
            Some(page) if !is_shown => self.open(page, window, cx),
            Some(_) => self.is_at_list = false,
            None => {}
        }

        cx.notify();
    }

    /// Goes to the list, and says whether it was not there already.
    pub fn go_back(&mut self, cx: &mut Context<Self>) -> bool {
        let was_at_list = self.is_at_list;
        self.is_at_list = true;
        cx.notify();
        !was_at_list
    }

    fn back(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        icon_button("back-to-list", icons::LEFT, "Back to the list", cx).on_click(cx.listener(
            |this, _, _, cx| {
                this.is_at_list = true;
                cx.notify();
            },
        ))
    }

    fn entries(&self, filter: Filter, has_back: bool, cx: &mut Context<Self>) -> AnyElement {
        let words = self.search.read(cx).value();
        let words = words.trim();
        let library = self.shelf.read(cx).library();
        let (name, entries, none) = if words.is_empty() {
            let (name, none) = match filter {
                Filter::All => ("All artefacts", "No artefacts yet"),
                Filter::Yours => ("Yours", "You have made no artefacts yet"),
                Filter::Public => ("Public", "Nothing is public"),
            };
            (name, library.filtered(filter), none)
        } else {
            let none = "No artefact or page has this in its title";
            ("Search", library.titled(words), none)
        };
        let nothing = entries.is_empty().then(|| {
            div()
                .px_3()
                .pt_4()
                .text_color(palette(cx).muted)
                .child(none)
        });
        let rows = entries.iter().map(|entry| self.entry(entry, cx));
        let rows: Vec<_> = rows.collect();
        let header = div()
            .h_flex()
            .w_full()
            .max_w(PAGE_WIDTH)
            .mx_auto()
            .gap_2()
            .when(has_back, |this| this.child(self.back(cx)))
            .child(title(name, px(20.), cx));
        div()
            .v_flex()
            .size_full()
            .child(Self::page_bar(header, has_back, cx))
            .child(
                page("artefacts-page").py(px(10.)).child(
                    div()
                        .v_flex()
                        .w_full()
                        .max_w(PAGE_WIDTH)
                        .mx_auto()
                        .children(rows)
                        .children(nothing),
                ),
            )
            .into_any_element()
    }

    fn entry(&self, entry: &Entry, cx: &mut Context<Self>) -> AnyElement {
        let target = entry.target;
        let (label, line) = artefact_line(entry, &self.reach, cx);
        let id = ElementId::Name(format!("entry-{target:?}").into());
        list_entry(id, label, false, cx)
            .min_h(row(px(46.), cx))
            .child(line)
            .on_click(cx.listener(move |this, _, window, cx| this.open(target, window, cx)))
            .into_any_element()
    }

    /// The collection that shows, if a person can put things in it.
    fn collection_on_screen(&self, cx: &App) -> Option<Uuid> {
        let Showing::One(reader) = &self.showing else {
            return None;
        };
        let library = self.shelf.read(cx).library();
        let collection = library.collection_of(reader.read(cx).target())?;
        collection.builtin.is_none().then_some(collection.id)
    }

    fn new_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (shelf, collection) = (self.shelf.clone(), self.collection_on_screen(cx));
        let is_making = self.shelf.read(cx).is_making();
        let menu = move |menu: Menu, _: &App| {
            let (page, uploaded) = (shelf.clone(), shelf.clone());
            let kinds = NEW.map(|(name, kind)| {
                let shelf = shelf.clone();
                let new = move |_: &mut Window, cx: &mut App| {
                    let request = Request::NewArtefact {
                        kind,
                        title: UNTITLED.to_owned(),
                        collection,
                    };
                    shelf.update(cx, |shelf, cx| shelf.act(request, cx));
                };
                Choice::new(name, new).picture(kind_icon(kind))
            });
            let menu = menu
                .scrolls()
                .choice(item("Page", icons::FILE, move |window, cx| {
                    new_page(&page, collection, window, cx);
                }))
                .separator();
            let upload = item("Upload a file", icons::UPLOAD, move |_, cx| {
                choose_file(uploaded.clone(), collection, cx);
            });
            menu.choices(kinds)
                .separator()
                .choice(upload.unavailable(is_making))
        };
        let label = "New page or artefact";
        let button = icon_button("new-artefact", icons::ADD, label, cx);
        MenuButton::new(button, label, Anchor::TopLeft, menu)
    }

    /// `is_small` moves the star and the history into it.
    fn more(
        &self,
        reader: &Entity<Reader>,
        entry: &Entry,
        is_small: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (this, shelf, target) = (cx.entity(), self.shelf.clone(), entry.target);
        let library = self.shelf.read(cx).library();
        let page = match target {
            Target::Page(page) => library.page(page).cloned(),
            Target::Artefact(_) => None,
        };
        let is_fixed = page
            .as_ref()
            .is_some_and(|page| page.is_read_only || page.is_instructions);
        let is_read_only = page.as_ref().is_some_and(|page| page.is_read_only);
        let (reader, entry) = (reader.clone(), entry.clone());
        let menu = move |menu: Menu, _: &App| {
            let inside = page.as_ref().filter(|_| !is_read_only).map(|page| {
                let place = Place {
                    collection_id: page.collection_id,
                    parent_id: Some(page.id),
                };
                let shelf = shelf.clone();
                item("Add a page inside", icons::ADD, move |_, cx| {
                    shelf.update(cx, |shelf, cx| shelf.act(Request::NewPage(place), cx));
                })
            });
            let named = shelf.clone();
            let rename = item("Rename", icons::EDIT, move |window, cx| {
                open_name(named.clone(), Named::Known(target), window, cx);
            });
            let moved = shelf.clone();
            let place = item("Move to…", icons::MOVE, move |window, cx| {
                open_place(moved.clone(), Placed::Known(target), window, cx);
            });
            let (starred, is_starred) = (shelf.clone(), entry.is_starred);
            let (picture, label) = star_look(is_starred);
            let star = item(label, picture, move |_, cx| {
                starred.update(cx, |shelf, cx| shelf.star(target, !is_starred, cx));
            });
            let versions = reader.clone();
            let history = item("History", icons::HISTORY, move |_, cx| {
                versions.update(cx, |reader, cx| reader.toggle(Below::History, cx));
            });
            let linked = shelf.clone();
            let copy = item("Copy link", icons::LINK, move |_, cx| {
                if let Some(link) = linked.read(cx).link_to(target) {
                    cx.write_to_clipboard(ClipboardItem::new_string(link));
                }
            });
            let opened = shelf.clone();
            let open = item("Open in Artefacts", icons::OPEN_IN, move |_, cx| {
                opened.update(cx, |shelf, cx| shelf.open_in_browser(target, cx));
            });
            let (saved, title) = (this.clone(), entry.title.clone());
            let download = match target {
                Target::Page(page) => item(
                    "Download as Markdown",
                    icons::DOWNLOAD,
                    move |window, cx| {
                        let title = title.clone();
                        saved.update(cx, |this, cx| this.download(page, title, window, cx));
                    },
                ),
                Target::Artefact(artefact) => {
                    let shelf = shelf.clone();
                    item("Download", icons::DOWNLOAD, move |_, cx| {
                        shelf.update(cx, |shelf, cx| shelf.download(artefact, cx));
                    })
                }
            };
            let (deleted, title) = (this.clone(), entry.title.clone());
            let delete = item("Delete", icons::DELETE, move |window, cx| {
                deleted.update(cx, |this, cx| this.delete(target, &title, window, cx));
            });
            let rename = (!is_read_only).then_some(rename).into_iter();
            let changes = rename.chain((!is_fixed).then_some(place));
            let small = [star, history].into_iter().filter(|_| is_small);
            let first = inside.into_iter().chain(changes).chain(small);
            let menu = menu.choices(first.chain([copy, open, download]));
            if is_fixed {
                menu
            } else {
                menu.separator().choice(delete.danger())
            }
        };
        let label = match target {
            Target::Page(_) => "More for this page",
            Target::Artefact(_) => "More for this artefact",
        };
        let button = icon_button("more-artefact", icons::MORE, label, cx);
        MenuButton::new(button, label, Anchor::TopRight, menu)
    }

    fn delete(&mut self, target: Target, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        let library = self.shelf.read(cx).library();
        let has_pages = matches!(target, Target::Page(page) if !library.inside(page).is_empty());
        let consequence = if has_pages {
            "The pages inside it are deleted too, with their versions and comments. You \
             cannot undo this."
        } else {
            "Its versions and comments are deleted too. You cannot undo this."
        };
        let this = cx.entity();
        let title = format!("Delete {title}?");
        let asked = confirm(title, consequence, "Delete", window, cx, move |_, cx| {
            this.update(cx, |this, cx| {
                this.showing = Showing::List(Filter::All);
                let delete = Request::Delete(target);
                this.shelf.update(cx, |shelf, cx| shelf.act(delete, cx));
                cx.notify();
            });
        });
        self.deleting = Some(asked);
    }

    /// Asks where the text of a page goes, and saves it there.
    fn download(&mut self, page: Uuid, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = format!("{}.md", title.replace(['/', '\\', ':'], "-"));
        let place = cx.prompt_for_new_path(&downloads(), Some(&name));
        let content = Content::Page(page);
        let text = self.shelf.read(cx).show(&content);
        let person = self.shelf.read(cx).person();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(place))) = place.await else {
                return;
            };
            let saved = match text.await {
                Ok(Shown::Markdown {
                    text,
                    is_cut: false,
                }) => {
                    let saving = cx.background_executor();
                    let at = place.clone();
                    let saved = saving.spawn(async move { save(&at, &text) }).await;
                    let finished = this.update(cx, |_, cx| touch::finish_saving(place, cx));
                    match (saved, finished) {
                        (Ok(()), Ok(finished)) => finished.await,
                        (saved, _) => saved,
                    }
                }
                Ok(_) => Err("This page is too large. Download it in Artefacts".to_owned()),
                Err(message) => Err(message),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let Err(message) = saved else {
                    return;
                };

                if this.shelf.read(cx).person() != person {
                    return;
                }

                let this = cx.weak_entity();
                let again = move |window: &mut Window, cx: &mut App| {
                    let title = title.clone();
                    let _ = this.update(cx, |this, cx| {
                        if this.shelf.read(cx).person() == person {
                            this.download(page, title, window, cx);
                        }
                    });
                };
                show_artefacts_failure("The page was not downloaded", message, again, window, cx);
            });
        })
        .detach();
    }

    fn one(&self, reader: &Entity<Reader>, has_back: bool, cx: &mut Context<Self>) -> AnyElement {
        let target = reader.read(cx).target();
        let known = reader.read(cx).entry(cx);
        let library = self.shelf.read(cx).library();
        let collection = library.collection_of(target).map(|collection| {
            div()
                .h_flex()
                .min_w_0()
                .gap(px(7.))
                .text_size(text(px(13.5), cx))
                .text_color(palette(cx).muted)
                .child(collection_symbol(collection, cx).size_4().flex_none())
                .child(one_line(collection.name.clone()))
                .child(icon(icons::RIGHT).size(px(13.)))
        });
        let is_small = has_back;
        let star = known.as_ref().filter(|_| !is_small).map(|entry| {
            let is_starred = entry.is_starred;
            let (picture, label) = star_look(is_starred);
            icon_button("star", picture, label, cx).on_click(cx.listener(move |this, _, _, cx| {
                this.shelf
                    .update(cx, |shelf, cx| shelf.star(target, !is_starred, cx));
            }))
        });
        let is_known = known.is_some();
        let comments = is_known.then(|| Reader::below_button(reader, Below::Comments, cx));
        let has_history = is_known && !is_small;
        let history = has_history.then(|| Reader::below_button(reader, Below::History, cx));
        let share = known.as_ref().map(|_| {
            quiet_button("share", "Share", cx).on_click(cx.listener(move |this, _, window, cx| {
                open_sharing(this.shelf.clone(), target, window, cx);
            }))
        });
        let more = known
            .as_ref()
            .map(|entry| self.more(reader, entry, is_small, cx));
        let header = div()
            .h_flex()
            .w_full()
            .min_w_0()
            .gap(px(7.))
            .when(has_back, |this| this.child(self.back(cx)))
            .children(collection.filter(|_| !is_small))
            .child(reader.read(cx).name(cx))
            .children(star)
            .children(comments)
            .children(history)
            .children(share)
            .children(more);
        let edited = known.map(|entry| {
            let edited = edited(&entry, &self.reach, cx);
            div()
                .id("edited")
                .test_support()
                .role(Role::Label)
                .aria_label(edited.clone())
                .px(px(18.))
                .text_size(text(px(13.), cx))
                .text_color(palette(cx).muted)
                .child(edited)
        });
        div()
            .v_flex()
            .size_full()
            .child(Self::page_bar(header, has_back, cx))
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(TEXT_WIDTH + px(36.))
                    .mx_auto()
                    .children(edited)
                    .child(div().flex_1().min_h_0().child(reader.clone())),
            )
            .into_any_element()
    }
}

impl Render for ArtefactsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let failed = match self.shelf.read(cx).status(cx) {
            Status::Connected => None,
            Status::Away(notice) => return self.away(notice, cx),
            Status::Unknown => {
                let bar = Self::bar(cx);
                let page = div().v_flex().size_full().child(bar).child(waiting());
                return page.into_any_element();
            }
            Status::Unreadable(message) => Some(message),
        };
        if let Some(message) = failed {
            let again = quiet_button("read-again", "Try again", cx).on_click(cx.listener(
                |this, _, _, cx| {
                    this.shelf.update(cx, Shelf::read);
                },
            ));
            let page = div()
                .v_flex()
                .max_w(px(380.))
                .mx_auto()
                .gap(px(16.))
                .p(px(20.))
                .child(problem("artefacts", message, cx))
                .child(div().flex().child(again));
            return div()
                .v_flex()
                .size_full()
                .child(Self::bar(cx))
                .child(page)
                .into_any_element();
        }

        let fits = page_width(window, cx) >= FITS_LIST;
        let is_at_list = self.is_at_list && !self.shelf.read(cx).is_making();
        let shows_page = fits || !is_at_list;
        let shows_list = fits || is_at_list;
        let is_making = self.shelf.read(cx).is_making();
        let page = shows_page.then(|| match &self.showing {
            _ if is_making => div()
                .v_flex()
                .size_full()
                .child(Self::page_bar(div(), !fits, cx))
                .child(waiting())
                .into_any_element(),
            Showing::List(filter) => self.entries(*filter, !fits, cx),
            Showing::One(reader) => self.one(reader, !fits, cx),
        });
        div()
            .flex()
            .size_full()
            .when(shows_list, |this| {
                this.child(self.sidebar(!fits, window, cx))
            })
            .children(page.map(|page| div().flex_1().min_w_0().h_full().child(page)))
            .into_any_element()
    }
}

/// Asks for the collection if none shows, and for a new one if there is none.
fn new_page(shelf: &Entity<Shelf>, collection: Option<Uuid>, window: &mut Window, cx: &mut App) {
    if let Some(collection_id) = collection {
        let place = Place {
            collection_id,
            parent_id: None,
        };
        shelf.update(cx, |shelf, cx| shelf.act(Request::NewPage(place), cx));
        return;
    }

    let has_collection = shelf.read(cx).library().own_collections().next().is_some();
    if has_collection {
        open_place(shelf.clone(), Placed::NewPage, window, cx);
    } else {
        open_name(shelf.clone(), Named::NewCollection, window, cx);
    }
}

fn choose_file(shelf: Entity<Shelf>, collection: Option<Uuid>, cx: &mut App) {
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Upload".into()),
    });
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(files))) = chosen.await else {
            return;
        };
        if let Some(file) = files.into_iter().next() {
            shelf.update(cx, |shelf, cx| shelf.upload(file, collection, cx));
        }
    })
    .detach();
}

fn star_look(is_starred: bool) -> (&'static [u8], &'static str) {
    if is_starred {
        (icons::STARRED, "Remove star")
    } else {
        (icons::STAR, "Star")
    }
}

/// Only the whole text appears at the place.
fn save(place: &Path, text: &str) -> Result<(), String> {
    let folder = place.parent().unwrap_or(place);
    let mut file = tempfile::NamedTempFile::new_in(folder).map_err(|error| error.to_string())?;
    let written = file.write_all(text.as_bytes());
    written.map_err(|error| error.to_string())?;
    file.persist(place).map_err(|error| error.to_string())?;
    Ok(())
}

fn collection_symbol(collection: &Collection, cx: &App) -> Icon {
    let colour = collection.colour.as_deref().unwrap_or_default();
    match &collection.icon {
        Some(name) => group_symbol(name, colour, cx),
        None => icon(icons::FOLDER).text_color(palette(cx).muted),
    }
}
