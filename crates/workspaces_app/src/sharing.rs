//! The dialog that says who can open an artefact or a page.

use artefacts_client::{Access, Level, Reader, Sharing, Target};
use gpui_kit::{
    component::{
        StyledExt, WindowExt,
        input::{InputEvent, InputState},
        spinner::Spinner,
        switch::Switch,
    },
    *,
};
use ui_appearance::{FormDialog, footer, group_symbol, palette, problem};
use uuid::Uuid;

use crate::{
    artefacts::{Reply, Request},
    controls::{TextBox, icon_button, main_button, quiet_button, row, text},
    icons::{self, icon},
    menu::pick,
    servers::ODD_ANSWER,
    shelf::{Forgotten, Shelf},
    widgets::{choice, one_line},
};

const LEVELS: [(&str, Option<Level>); 4] = [
    ("Can edit", Some(Level::Edit)),
    ("Can suggest", Some(Level::Suggest)),
    ("Can view", Some(Level::View)),
    ("No access", None),
];

struct ShareForm {
    shelf: Entity<Shelf>,
    target: Target,
    sharing: Option<Sharing>,
    /// What was refused, for a person to read, and what to try again.
    refused: Option<(SharedString, Request)>,
    /// Changes that were not answered yet.
    waiting: usize,
    /// The name in the link, while the person writes it.
    name: Option<Entity<InputState>>,
    name_problem: Option<SharedString>,
}

pub fn open_sharing(shelf: Entity<Shelf>, target: Target, window: &mut Window, cx: &mut App) {
    let Some(entry) = shelf.read(cx).library().entry(target) else {
        return;
    };
    let view = cx.new(|cx| {
        cx.subscribe_in(&shelf, window, |_, _, _: &Forgotten, window, cx| {
            window.close_dialog(cx);
        })
        .detach();
        let mut form = ShareForm {
            shelf,
            target,
            sharing: None,
            refused: None,
            waiting: 0,
            name: None,
            name_problem: None,
        };
        form.ask(Request::Sharing(target), window, cx);
        form
    });
    let submit = view.clone();
    FormDialog::new(format!("Share {}", entry.title)).open(
        view,
        move |window, cx| {
            submit.update(cx, |form, cx| {
                if form.name.is_some() {
                    form.save_name(window, cx);
                }
            });
        },
        window,
        cx,
    );
}

impl ShareForm {
    /// Shows a change at once, and takes it back if it is refused.
    fn ask(&mut self, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.sharing.clone();
        self.refused = None;
        self.expect(&request);
        self.waiting += 1;
        cx.notify();
        let answer = self.shelf.read(cx).ask(request.clone());
        cx.spawn_in(window, async move |this, cx| {
            let sharing = match answer.await {
                Ok(Reply::Sharing(sharing)) => Ok(sharing),
                Ok(_) => Err(ODD_ANSWER.to_owned()),
                Err(message) => Err(message),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.waiting -= 1;
                match sharing {
                    Ok(sharing) if this.is_of_this(&request) => {
                        if this.waiting == 0 {
                            this.sharing = Some(sharing);
                        }
                    }
                    Ok(_) => this.ask(Request::Sharing(this.target), window, cx),
                    Err(message) => {
                        this.sharing = before;
                        this.refuse(request, message, window, cx);
                    }
                }

                cx.notify();
            });
        })
        .detach();
    }

    /// Also what is shown in a page can be made public here.
    fn is_of_this(&self, request: &Request) -> bool {
        !matches!(request, Request::Publish { target, .. } if *target != self.target)
    }

    fn expect(&mut self, request: &Request) {
        let Some(sharing) = &mut self.sharing else {
            return;
        };
        match request {
            Request::Share { reader, level, .. } => {
                let known = sharing.access.iter().position(|row| row.reader == *reader);
                match (known, level) {
                    (Some(known), Some(level)) => sharing.access[known].level = *level,
                    (Some(known), None) => {
                        sharing.access.remove(known);
                    }
                    (None, Some(level)) => {
                        let group = sharing
                            .groups
                            .iter()
                            .find(|group| Reader::Group(group.id) == *reader);
                        let added = group.map(|group| Access {
                            reader: reader.clone(),
                            name: group.name.clone(),
                            level: *level,
                        });
                        sharing.access.extend(added);
                    }
                    (None, None) => {}
                }
            }
            Request::Publish { target, is_public } if *target == self.target => {
                sharing.link.is_public = *is_public;
            }
            Request::Publish {
                target: Target::Artefact(id),
                ..
            } => sharing
                .link
                .private_artefacts
                .retain(|artefact| artefact.id != *id),
            Request::NameLink { name, .. } => {
                let link = &mut sharing.link;
                link.url = link.url.replacen(&link.name, name, 1);
                name.clone_into(&mut link.name);
            }
            _ => {}
        }
    }

    fn refuse(
        &mut self,
        request: Request,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Request::NameLink { name, .. } = &request {
            self.write_name(name.clone(), window, cx);
            self.name_problem = Some(message.into());
        } else {
            self.refused = Some((message.into(), request));
        }
    }

    fn write_name(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.name_problem = None;
                cx.notify();
            }
        })
        .detach();
        self.name = Some(input);
        self.name_problem = None;
        cx.notify();
    }

    fn save_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = &self.name else {
            return;
        };
        let name = input.read(cx).value().trim().to_lowercase();
        let known = self.sharing.as_ref().map(|sharing| &sharing.link.name);
        if name.is_empty() {
            self.name_problem = Some("Enter an address".into());
            input.update(cx, |input, cx| input.focus(window, cx));
        } else if known == Some(&name) {
            self.name = None;
        } else {
            self.name = None;
            let target = self.target;
            self.ask(Request::NameLink { target, name }, window, cx);
        }

        cx.notify();
    }

    fn line() -> Div {
        div().h_flex().w_full().min_w_0().gap(px(9.))
    }

    fn reader(&self, access: &Access, sharing: &Sharing, cx: &mut Context<Self>) -> Div {
        let muted = palette(cx).muted;
        let group = sharing
            .groups
            .iter()
            .find(|group| Reader::Group(group.id) == access.reader);
        let symbol = match &access.reader {
            Reader::Chat(_) => icon(icons::COMMENTS).text_color(muted),
            Reader::Group(_) => {
                let look = group.and_then(|group| Some((group.icon.as_deref()?, group)));
                match look {
                    Some((name, group)) => {
                        group_symbol(name, group.colour.as_deref().unwrap_or_default(), cx)
                    }
                    None => icon(icons::PERSON).text_color(muted),
                }
            }
        };
        let is_only = sharing.access.len() == 1 && matches!(access.reader, Reader::Group(_));
        let name = if is_only {
            format!("Everyone in {}", access.name)
        } else {
            access.name.clone()
        };
        let chosen = Some(access.level);
        let level = LEVELS.iter().find(|(_, level)| *level == chosen);
        let level = level.map_or("Can view", |(name, _)| *name);
        let options: Vec<(SharedString, Option<Level>, bool)> = LEVELS
            .iter()
            .map(|(name, level)| (SharedString::from(*name), *level, *level == chosen))
            .collect();
        let (id, label) = match &access.reader {
            Reader::Group(group) => (group.to_string(), &access.name),
            Reader::Chat(chat) => (chat.clone(), &access.name),
        };
        let button = quiet_button(ElementId::Name(format!("level-{id}").into()), level, cx)
            .accessibility_label(format!("Access for {label}: {level}"));
        let (this, reader, target) = (cx.entity(), access.reader.clone(), self.target);
        let levels = pick("Access", button, options, move |level, window, cx| {
            let reader = reader.clone();
            let share = Request::Share {
                target,
                reader,
                level,
            };
            this.update(cx, |this, cx| this.ask(share, window, cx));
        });
        Self::line()
            .min_h(row(px(34.), cx))
            .child(symbol.size_4().flex_none())
            .child(one_line(name).flex_1())
            .child(levels)
    }

    fn add_group(&self, sharing: &Sharing, cx: &mut Context<Self>) -> Option<AnyElement> {
        let has_access = |id: Uuid| -> bool {
            sharing
                .access
                .iter()
                .any(|row| row.reader == Reader::Group(id))
        };
        let groups = sharing.groups.iter().filter(|group| !has_access(group.id));
        let options: Vec<(SharedString, Uuid, bool)> = groups
            .map(|group| (group.name.clone().into(), group.id, false))
            .collect();
        if options.is_empty() {
            return None;
        }

        let button = choice("add-group", icon(icons::ADD), "Access", "Add a group", cx);
        let (this, target) = (cx.entity(), self.target);
        let add = pick("Add a group", button, options, move |group, window, cx| {
            let share = Request::Share {
                target,
                reader: Reader::Group(group),
                level: Some(Level::View),
            };
            this.update(cx, |this, cx| this.ask(share, window, cx));
        });
        Some(div().flex().child(add).into_any_element())
    }

    fn link(&self, sharing: &Sharing, cx: &mut Context<Self>) -> Div {
        let muted = palette(cx).muted;
        let (url, name) = (sharing.link.url.clone(), sharing.link.name.clone());
        let shown = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
        let shown = shown.trim_end_matches('/').to_owned();
        if let Some(input) = &self.name {
            let end = shown.strip_prefix(&name).unwrap_or_default().to_owned();
            return div()
                .v_flex()
                .gap_2()
                .children(
                    self.name_problem
                        .clone()
                        .map(|failed| problem("link", failed, cx)),
                )
                .child(
                    Self::line()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(TextBox::new("Address", input)),
                        )
                        .child(div().flex_none().text_color(muted).child(end)),
                )
                .child(
                    footer()
                        .mt(px(2.))
                        .child(
                            quiet_button("keep-link", "Cancel", cx).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.name = None;
                                    cx.notify();
                                },
                            )),
                        )
                        .child(main_button("save-link", "Save", cx).on_click(
                            cx.listener(|this, _, window, cx| this.save_name(window, cx)),
                        )),
                );
        }

        div().child(
            Self::line()
                .min_h(row(px(38.), cx))
                .pl(px(11.))
                .pr(px(5.))
                .rounded(px(8.))
                .bg(palette(cx).raised)
                .child(one_line(shown).flex_1())
                .child(
                    icon_button("change-link", icons::EDIT, "Change the address", cx).on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.write_name(name.clone(), window, cx);
                        }),
                    ),
                )
                .child(
                    icon_button("copy-public-link", icons::LINK, "Copy the public link", cx)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                        }),
                ),
        )
    }

    /// What else is public with it, and what in it is not.
    fn included(&self, sharing: &Sharing, cx: &mut Context<Self>) -> Div {
        let muted = palette(cx).muted;
        let inside = &sharing.link.inside;
        let title = self.shelf.read(cx).library().entry(self.target);
        let title = title.map(|entry| entry.title).unwrap_or_default();
        let now = match inside.len() {
            0 => String::new(),
            1 | 2 => format!("{}, and ", inside.join(" and ")),
            many => format!("the {many} pages inside {title}, and "),
        };
        let included = matches!(self.target, Target::Page(_))
            .then(|| format!("Includes {now}any page added inside {title} later."));
        let private = sharing.link.private_artefacts.iter().map(|artefact| {
            let target = Target::Artefact(artefact.id);
            let publish = quiet_button(
                ElementId::Name(format!("publish-{}", artefact.id).into()),
                "Make public",
                cx,
            )
            .accessibility_label(format!("Make {} public", artefact.title))
            .on_click(cx.listener(move |this, _, window, cx| {
                let is_public = true;
                this.ask(Request::Publish { target, is_public }, window, cx);
            }));
            let said = format!("{} is private. Visitors see only its name.", artefact.title);
            Self::line()
                .child(div().flex_1().min_w_0().child(said))
                .child(publish)
        });
        let private: Vec<_> = private.collect();
        div()
            .v_flex()
            .gap_2()
            .text_size(text(px(13.), cx))
            .text_color(muted)
            .children(included)
            .children(private)
    }

    fn body(&self, sharing: &Sharing, cx: &mut Context<Self>) -> Div {
        let rows = sharing.access.iter();
        let rows: Vec<_> = rows.map(|row| self.reader(row, sharing, cx)).collect();
        let is_public = sharing.link.is_public;
        let target = self.target;
        let public = Switch::new("public-link")
            .checked(is_public)
            .accessibility_label("Public link")
            .on_click(cx.listener(move |this, is_public: &bool, window, cx| {
                let is_public = *is_public;
                this.ask(Request::Publish { target, is_public }, window, cx);
            }));
        let public = Self::line()
            .min_h(row(px(34.), cx))
            .child(
                icon(icons::PUBLIC)
                    .size_4()
                    .flex_none()
                    .text_color(palette(cx).muted),
            )
            .child(one_line("Public link").flex_1())
            .child(public);
        div()
            .v_flex()
            .gap(px(6.))
            .children(rows)
            .children(self.add_group(sharing, cx))
            .child(public)
            .children(is_public.then(|| self.link(sharing, cx)))
            .children(is_public.then(|| self.included(sharing, cx)))
    }
}

impl Render for ShareForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let failed = self.refused.clone().map(|(message, request)| {
            let again = quiet_button("share-again", "Try again", cx).on_click(
                cx.listener(move |this, _, window, cx| this.ask(request.clone(), window, cx)),
            );
            Self::line()
                .child(problem("share", message, cx).flex_1())
                .child(again)
        });
        let body = match self.sharing.clone() {
            Some(sharing) => Some(self.body(&sharing, cx)),
            None if self.refused.is_none() => Some(
                div()
                    .flex()
                    .justify_center()
                    .py(px(20.))
                    .child(Spinner::new()),
            ),
            None => None,
        };
        div()
            .v_flex()
            .gap(px(14.))
            .children(failed)
            .children(body)
            .child(
                footer().mt(px(2.)).child(
                    quiet_button("close-share", "Close", cx)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    }
}
