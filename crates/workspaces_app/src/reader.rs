//! One artefact or page, with its comments.

use std::mem;

use artefacts_client::{Author, Comment, Content, Target, Version};
use gpui_kit::{
    component::{
        IconName, Sizable, StyledExt,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use jiff::Timestamp;
use runtime_protocol::id::Timestamp as At;
use ui_appearance::{palette, problem, typing_edge};
use ui_artefacts::{
    draw::{self, Shown, kind_icon, kind_name},
    library::Entry,
};
use ui_chat::touch;

use crate::{
    artefacts::{Reply, Request},
    controls::{icon_button, list_entry, main_button, text},
    git_panel::empty,
    icons,
    reach::Reach,
    servers::{ODD_ANSWER, SLOW},
    shelf::{AnotherPerson, Shelf},
    widgets::{one_line, title},
};

/// What shows under the artefact.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Below {
    Comments,
    History,
}

pub struct Reader {
    reach: Reach,
    shelf: Entity<Shelf>,
    target: Target,
    /// What was asked for last, and when it was edited.
    asked: Option<(Content, Timestamp)>,
    shown: Option<Result<Shown, SharedString>>,
    comments: Vec<Comment>,
    comment_problem: Option<SharedString>,
    /// The newest first.
    versions: Vec<Version>,
    versions_problem: Option<SharedString>,
    /// The version that shows, unless it is the newest.
    version: Option<u32>,
    /// How often the shelf had read everything when this was last looked at.
    readings: u64,
    below: Option<Below>,
    input: Entity<InputState>,
    /// Comments that are being sent, and whether that is slow.
    sending: Vec<(usize, SharedString, bool)>,
    last_sent: usize,
}

impl Reader {
    pub fn new(
        reach: Reach,
        shelf: Entity<Shelf>,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Comment"));
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.send(window, cx);
            }
        })
        .detach();
        cx.observe(&shelf, |this, _, cx| this.follow(cx)).detach();
        cx.subscribe_in(&shelf, window, |this, _, _: &AnotherPerson, window, cx| {
            this.sending.clear();
            this.comment_problem = None;
            this.input
                .update(cx, |input, cx| input.set_value("", window, cx));
            cx.notify();
        })
        .detach();
        let mut this = Self {
            reach,
            shelf,
            target,
            asked: None,
            shown: None,
            comments: Vec::new(),
            comment_problem: None,
            versions: Vec::new(),
            versions_problem: None,
            version: None,
            readings: 0,
            below: None,
            input,
            sending: Vec::new(),
            last_sent: 0,
        };
        this.follow(cx);
        this
    }

    pub fn target(&self) -> Target {
        self.target
    }

    /// `None` once it is gone.
    pub fn entry(&self, cx: &App) -> Option<Entry> {
        self.shelf.read(cx).library().entry(self.target)
    }

    /// The lists were read again, so its content or a comment may be new.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if let Some(entry) = self.entry(cx) {
            self.read_comments(cx);
            if self.below == Some(Below::History) && self.is_newer(&entry) {
                self.read_versions(cx);
            }
        }

        let readings = self.shelf.read(cx).readings();
        let was_read_again = mem::replace(&mut self.readings, readings) != readings;
        if was_read_again && matches!(self.shown, Some(Err(_))) {
            self.asked = None;
        }

        self.show(cx);
    }

    fn is_newer(&self, entry: &Entry) -> bool {
        let asked = self.asked.as_ref();
        asked.is_none_or(|(_, edited_at)| *edited_at != entry.edited_at)
    }

    /// Reads the version that should show, unless it was read already.
    fn show(&mut self, cx: &mut Context<Self>) {
        let library = self.shelf.read(cx).library();
        let edited_at = library.entry(self.target).map(|entry| entry.edited_at);
        let version = self
            .version
            .and_then(|version| self.versions.iter().find(|known| known.version == version));
        let content = match (version, self.target) {
            (None, target) => library.content(target),
            (Some(version), Target::Page(page)) => Some(Content::PageVersion {
                page,
                version: version.version,
            }),
            (Some(version), Target::Artefact(artefact)) => library
                .artefact(artefact)
                .and_then(|artefact| artefact.at(version).content()),
        };
        let wanted = content.zip(edited_at);
        if self.asked != wanted {
            self.asked.clone_from(&wanted);
            match wanted {
                Some((content, _)) => self.read(content, cx),
                None => self.shown = None,
            }
        }

        if edited_at.is_none() {
            self.comments.clear();
            self.versions.clear();
        }

        cx.notify();
    }

    fn read(&self, content: Content, cx: &mut Context<Self>) {
        let answer = self.shelf.read(cx).show(&content);
        let asked = self.asked.clone();
        cx.spawn(async move |this, cx| {
            let shown = answer.await.map_err(SharedString::from);
            let _ = this.update(cx, |this, cx| {
                if this.asked == asked {
                    this.shown = Some(shown);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn read_comments(&self, cx: &mut Context<Self>) {
        let target = self.target;
        let answer = self.shelf.read(cx).comments(target);
        cx.spawn(async move |this, cx| {
            let Ok(comments) = answer.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.comments = comments;
                cx.notify();
            });
        })
        .detach();
    }

    fn read_versions(&mut self, cx: &mut Context<Self>) {
        self.versions_problem = None;
        let request = Request::Versions(self.target);
        let answer = self.shelf.read(cx).ask(request);
        cx.spawn(async move |this, cx| {
            let versions = match answer.await {
                Ok(Reply::Versions(versions)) => Ok(versions),
                Ok(_) => Err(ODD_ANSWER.to_owned()),
                Err(message) => Err(message),
            };
            let _ = this.update(cx, |this, cx| {
                match versions {
                    Ok(versions) => this.versions = versions,
                    Err(message) => this.versions_problem = Some(message.into()),
                }

                cx.notify();
            });
        })
        .detach();
    }

    /// Shows this under the artefact, or nothing if it already does.
    pub fn toggle(&mut self, below: Below, cx: &mut Context<Self>) {
        self.below = (self.below != Some(below)).then_some(below);
        if self.below == Some(Below::History) {
            self.read_versions(cx);
        } else {
            self.version = None;
        }

        self.show(cx);
    }

    fn restore(&mut self, version: u32, cx: &mut Context<Self>) {
        let target = self.target;
        let restore = Request::Restore { target, version };
        self.shelf.update(cx, |shelf, cx| shelf.act(restore, cx));
        self.toggle(Below::History, cx);
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.input.read(cx).value().trim().to_owned();
        if body.is_empty() {
            return self.input.update(cx, |input, cx| input.focus(window, cx));
        }

        self.last_sent += 1;
        let id = self.last_sent;
        self.sending.push((id, body.clone().into(), false));
        self.comment_problem = None;
        self.below = Some(Below::Comments);
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW).await;
            let _ = this.update(cx, |this, cx| {
                let mut sending = this.sending.iter_mut();
                if let Some((.., is_slow)) = sending.find(|(known, ..)| *known == id) {
                    *is_slow = true;
                    cx.notify();
                }
            });
        })
        .detach();

        let (shelf, target) = (self.shelf.clone(), self.target);
        let sent = shelf.read(cx).comment(target, body.clone());
        cx.spawn_in(window, async move |this, cx| {
            let sent = sent.await;
            let comments = cx.update(|_, cx| shelf.read(cx).comments(target));
            let comments = match (&sent, comments) {
                (Ok(_), Ok(comments)) => comments.await.ok(),
                _ => None,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let sending = this.sending.len();
                this.sending.retain(|(known, ..)| *known != id);
                if this.sending.len() == sending {
                    return;
                }

                if let Some(comments) = comments {
                    this.comments = comments;
                }

                if let Err(message) = sent {
                    this.comment_problem =
                        Some(format!("The comment was not sent. {message}").into());
                    this.input.update(cx, |input, cx| {
                        if input.value().is_empty() {
                            input.set_value(body, window, cx);
                        }
                    });
                }

                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn below_button(reader: &Entity<Self>, below: Below, cx: &App) -> Button {
        let is_shown = reader.read(cx).below == Some(below);
        let (id, picture, label) = match below {
            Below::Comments => ("comments", icons::COMMENTS, "Comments"),
            Below::History => ("versions", icons::HISTORY, "History"),
        };
        let reader = reader.clone();
        icon_button(id, picture, label, cx)
            .toggled(is_shown)
            .on_click(move |_, _, cx| reader.update(cx, |this, cx| this.toggle(below, cx)))
    }

    pub fn open_button(reader: &Entity<Self>, cx: &App) -> Button {
        let this = reader.read(cx);
        let (shelf, target) = (this.shelf.clone(), this.target);
        icon_button("open-in-artefacts", icons::OPEN_IN, "Open in Artefacts", cx).on_click(
            move |_, _, cx| {
                shelf.update(cx, |shelf, cx| shelf.open_in_browser(target, cx));
            },
        )
    }

    /// The picture and name, for the top of a panel.
    pub fn name(&self, cx: &App) -> Div {
        let entry = self.entry(cx);
        div()
            .h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(7.))
            .children(entry.map(|entry| {
                div()
                    .h_flex()
                    .min_w_0()
                    .gap(px(7.))
                    .child(
                        kind_icon(entry.kind)
                            .size(px(17.))
                            .flex_none()
                            .text_color(palette(cx).muted),
                    )
                    .child(title(entry.title, px(13.5), cx))
            }))
    }

    fn body(&self, entry: &Entry, cx: &App) -> AnyElement {
        let name = SharedString::from(entry.title.clone());
        match &self.shown {
            Some(Ok(shown)) => draw::content(shown, &name, cx),
            Some(Err(message)) => problem("artefact", message.clone(), cx).into_any_element(),
            None if self.asked.is_some() => div()
                .flex()
                .justify_center()
                .pt(px(40.))
                .child(Spinner::new().small())
                .into_any_element(),
            None => {
                let kind = kind_name(entry.kind);
                div()
                    .text_color(palette(cx).muted)
                    .child(format!("{kind}: open it in Artefacts to see it"))
                    .into_any_element()
            }
        }
    }

    fn all_comments(&self, cx: &App) -> Div {
        let colours = *palette(cx);
        let shown = draw::comments(&self.comments, |at| moment(at, &self.reach, cx), cx);
        let sending = self.sending.iter().map(|(id, body, _)| {
            div()
                .id(("sending", *id))
                .test_support()
                .role(Role::ListItem)
                .aria_label(SharedString::from(format!("You: {body}")))
                .child(body.clone())
        });
        let is_slow = self.sending.iter().any(|(_, _, is_slow)| *is_slow);
        let has_none = self.comments.iter().all(|comment| comment.resolved);
        let has_none = has_none && self.sending.is_empty();
        div()
            .v_flex()
            .gap(px(12.))
            .children(is_slow.then(|| Spinner::new().small()))
            .child(shown)
            .children(sending)
            .when(has_none, |this| {
                this.text_size(text(px(13.), cx))
                    .text_color(colours.muted)
                    .child("No comments yet")
            })
    }
}

impl Reader {
    fn all_versions(&self, cx: &mut Context<Self>) -> Div {
        let muted = palette(cx).muted;
        let newest = self.versions.first().map(|version| version.version);
        let shown = self.version.or(newest);
        let failed = self.versions_problem.clone();
        let rows = self.versions.iter().map(|version| {
            let number = version.version;
            let when = version.updated_at.unwrap_or(version.created_at);
            let when = moment(when, &self.reach, cx);
            let author = match version.author_kind {
                Author::Person => "You",
                Author::Agent => version.author_name.as_str(),
            };
            let said = version.note.iter().map(String::as_str);
            let detail = [author].into_iter().chain(said).collect::<Vec<_>>();
            let detail = detail.join(", ");
            let label = format!("Version {number}, {when}, {detail}");
            list_entry(("version", number), label, shown == Some(number), cx)
                .py(px(6.))
                .child(
                    div()
                        .v_flex()
                        .min_w_0()
                        .child(one_line(when).text_size(text(px(13.5), cx)))
                        .child(
                            one_line(detail)
                                .text_size(text(px(12.5), cx))
                                .text_color(muted),
                        ),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.version = (Some(number) != newest).then_some(number);
                    this.show(cx);
                }))
        });
        let rows: Vec<_> = rows.collect();
        let is_waiting = rows.is_empty() && failed.is_none();
        div()
            .v_flex()
            .gap(px(2.))
            .children(failed.map(|failed| problem("versions", failed, cx)))
            .when(is_waiting, |this| this.child(Spinner::new().small()))
            .children(rows)
    }

    fn write_comment(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let is_touch = touch::is_on(cx);
        let failed = self.comment_problem.clone();
        let send = Button::new("send-comment")
            .primary()
            .map(|button| {
                if is_touch {
                    let button = button.with_size(touch::KIT_SIZE).size(touch::PRESSED);
                    button.rounded(px(24.))
                } else {
                    button.small()
                }
            })
            .icon(IconName::ArrowUp)
            .accessibility_label("Send comment")
            .tooltip("Send comment")
            .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)));
        let is_typing = self.input.focus_handle(cx).is_focused(window);
        let composer = div()
            .h_flex()
            .min_h(px(42.))
            .map(|this| {
                if is_touch {
                    this.pl_2().rounded(px(24.))
                } else {
                    this.pr(px(5.)).rounded(px(9.))
                }
            })
            .bg(palette(cx).raised)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.input)
                        .appearance(false)
                        .aria_label("Comment"),
                ),
            )
            .child(send);
        div()
            .v_flex()
            .flex_none()
            .gap_2()
            .p(px(12.))
            .children(failed.map(|failed| problem("comment", failed, cx)))
            .child(if is_touch {
                composer
            } else {
                typing_edge(composer, is_typing, false, cx)
            })
    }

    fn restore_button(&self, cx: &mut Context<Self>) -> Option<Div> {
        let version = self.version?;
        let is_read_only = match self.target {
            Target::Page(page) => {
                let page = self.shelf.read(cx).library().page(page)?;
                page.is_read_only
            }
            Target::Artefact(_) => false,
        };
        let button = main_button("restore-version", "Restore this version", cx)
            .on_click(cx.listener(move |this, _, _, cx| this.restore(version, cx)));
        (!is_read_only).then(|| div().flex().flex_none().p(px(12.)).child(button))
    }
}

impl Render for Reader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let raised = palette(cx).raised;
        let Some(entry) = self.entry(cx) else {
            return empty("This was deleted, or you can no longer open it", cx)
                .size_full()
                .into_any_element();
        };

        let body = self.body(&entry, cx);
        let below = self.below.map(|below| {
            let (id, label, body) = match below {
                Below::Comments => ("comments-list", "Comments", self.all_comments(cx)),
                Below::History => ("versions-list", "History", self.all_versions(cx)),
            };
            div()
                .id(id)
                .role(Role::List)
                .aria_label(label)
                .flex_none()
                .max_h(relative(0.45))
                .overflow_y_scroll()
                .px(px(18.))
                .py(px(12.))
                .bg(raised)
                .child(body)
        });
        let foot = match self.below {
            Some(Below::History) => self.restore_button(cx),
            Some(Below::Comments) | None => Some(self.write_comment(window, cx)),
        };
        div()
            .v_flex()
            .size_full()
            .child(
                div()
                    .id("artefact")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(18.))
                    .py(px(14.))
                    .child(body),
            )
            .children(below)
            .children(foot)
            .into_any_element()
    }
}

fn moment(at: Timestamp, reach: &Reach, cx: &App) -> String {
    let at = At(at.as_millisecond().try_into().unwrap_or_default());
    reach.moment(at, cx)
}

/// Who edited it and when, as the page of it says.
pub fn edited(entry: &Entry, reach: &Reach, cx: &App) -> SharedString {
    let when = moment(entry.edited_at, reach, cx);
    format!("Edited {when} by {}", entry.edited_by).into()
}

/// A line of a list of artefacts, with its kind and when it was edited.
pub fn artefact_line(entry: &Entry, reach: &Reach, cx: &App) -> (SharedString, Div) {
    let when = moment(entry.edited_at, reach, cx);
    let detail = format!("{}, {when}", kind_name(entry.kind));
    let label = format!("{}, {detail}", entry.title).into();
    let is_touch = touch::is_on(cx);
    let line = div()
        .h_flex()
        .w_full()
        .min_w_0()
        .gap(px(if is_touch { 14. } else { 9. }))
        .child(
            kind_icon(entry.kind)
                .size_4()
                .flex_none()
                .text_color(palette(cx).muted),
        )
        .child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .line_height(px(if is_touch { 21. } else { 17. }))
                .child(
                    one_line(entry.title.clone())
                        .text_size(text(px(13.5), cx))
                        .text_color(palette(cx).text),
                )
                .child(
                    one_line(detail)
                        .text_size(text(px(12.5), cx))
                        .text_color(palette(cx).muted),
                ),
        );
    (label, line)
}
