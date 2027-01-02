//! How each thing in a chat is drawn.

use agent_client_protocol::v2::schema::{
    PermissionOption, PermissionOptionKind, RequestPermissionOutcome, RequestPermissionResponse,
    SelectedPermissionOutcome,
};
use gpui_kit::{
    component::{
        ActiveTheme, Icon, IconName, Sizable, StyledExt,
        button::Button,
        clipboard::Clipboard,
        menu::{PopupMenu, PopupMenuItem},
        spinner::Spinner,
        text::{TextView, TextViewStyle},
        tooltip::Tooltip,
    },
    prelude::FluentBuilder,
    *,
};
use jiff::ZonedDateTime;
use runtime_protocol::{
    id::{ChatId, Mark, PromptId, Timestamp},
    log::ExitCause,
    raw::RawJson,
};
use ui_appearance::{
    Times, appearance, code_size, filled_button, focus_line_inside, main_button, palette,
    quiet_button, row, split_button, spoken, text,
    times::{absolute, has_passed, moment},
};

use crate::{
    chats::{Action, Chats},
    form::{self, Form},
    images::Message,
    picture::pictures,
    steps::Summary,
    touch::{self, Entry, Sheet},
    transcript::{
        Answer, Ask, Call, Delivery, Detail, Item, Notice, Question, Tool, ToolState, WaitingPrompt,
    },
    view::ChatView,
};

/// Where a row is, and what it shows, so that its state never moves to another chat or row.
#[derive(Clone, Copy)]
pub struct Place {
    pub chat: ChatId,
    pub index: usize,
    pub of: RowOf,
}

/// What a row shows, wherever it is.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowOf {
    /// The item that began with this entry.
    Entry(Mark),
    Waiting(PromptId),
}

impl Place {
    fn id(self, part: &str) -> ElementId {
        let of = match self.of {
            RowOf::Entry(mark) => format!("{}-{}", mark.term.0, mark.position.0),
            RowOf::Waiting(prompt) => prompt.to_string(),
        };
        ElementId::Name(format!("{part}-{}-{of}", self.chat).into())
    }
}

pub const ARCHIVE: &[u8] = include_bytes!("../icons/archive.svg");
pub const ATTACH: &[u8] = include_bytes!("../icons/attach.svg");
pub const BRANCH: &[u8] = include_bytes!("../icons/branch.svg");
pub const CLOSE: &[u8] = include_bytes!("../icons/close.svg");
pub const DELETE: &[u8] = include_bytes!("../icons/delete.svg");
pub const FOLDER: &[u8] = include_bytes!("../icons/folder.svg");
pub const MACHINE: &[u8] = include_bytes!("../icons/machine.svg");
pub const NO_WEB: &[u8] = include_bytes!("../icons/no_web.svg");
pub const RESTORE: &[u8] = include_bytes!("../icons/restore.svg");
pub const ROUTE: &[u8] = include_bytes!("../icons/route.svg");
pub const SANDBOX: &[u8] = include_bytes!("../icons/sandbox.svg");
pub const SEARCH: &[u8] = include_bytes!("../icons/search.svg");
pub const SETTINGS: &[u8] = include_bytes!("../icons/settings.svg");
const THOUGHT: &[u8] = include_bytes!("../icons/thought.svg");
pub const WEB: &[u8] = include_bytes!("../icons/web.svg");

pub fn icon(picture: &[u8]) -> Icon {
    Icon::default().data(picture)
}

/// `form` holds what a person has filled in so far, when the item asks for it.
pub fn item(
    place: Place,
    item: &Item,
    open: bool,
    form: Option<Entity<Form>>,
    chats: &Entity<Chats>,
    cx: &mut Context<ChatView>,
) -> AnyElement {
    match item {
        Item::Prompt(message) => prompt(place, message, cx),
        Item::TurnedAway(message) => {
            let chat = chats.read(cx).chat(place.chat);
            let offered = chat.is_some_and(|chat| chat.transcript.offers_resend());
            turned_away(place, message, offered, cx)
        }
        Item::Answer(message) => answer(place, message, cx),
        Item::Thought(message) => {
            let line = FoldLine {
                id: place.id("fold"),
                icon: Some(icon(THOUGHT).size(px(15.)).into_any_element()),
                title: "Thoughts".to_owned(),
                state: None,
                label: "Thoughts".to_owned(),
                open,
            };
            div()
                .v_flex()
                .gap_2()
                .child(line.draw(move |this, cx| this.fold(place, cx), cx))
                .when(open, |this| this.child(answer(place, message, cx)))
                .into_any_element()
        }
        Item::Tool(tool) => tool_call(place, tool, open, cx),
        Item::Question(question) => ask(place, question, open, form, cx),
        Item::Moved {
            machine,
            missing_files,
        } => {
            let machine = chats.read(cx).machine_name(machine);
            let machine = machine.unwrap_or("another machine").to_owned();
            moved(place, &machine, missing_files, open, cx)
        }
        Item::Shortened(summary) => shortened(place, summary, open, cx),
        Item::NotShortened { reason } => not_shortened(place, reason, cx),
        Item::Notice(notice) => tell(place, notice, chats, cx),
    }
}

fn answer(place: Place, message: &Message, cx: &App) -> AnyElement {
    if message.images.is_empty() {
        return markdown(place, &message.text, cx);
    }

    div()
        .v_flex()
        .gap_2()
        .child(markdown(place, &message.text, cx))
        .child(pictures(&place.id("answer"), &message.images, cx))
        .into_any_element()
}

fn prompt(place: Place, message: &Message, cx: &App) -> AnyElement {
    let label = match message.images.len() {
        0 => format!("You: {}", message.text),
        1 => format!("You, with an image: {}", message.text),
        count => format!("You, with {count} images: {}", message.text),
    };
    let id = place.id("prompt");
    let images = (!message.images.is_empty()).then(|| pictures(&id, &message.images, cx));
    let text = (!message.text.is_empty()).then(|| message.text.clone());
    let is_touch = touch::is_on(cx);
    div()
        .h_flex()
        .justify_end()
        .child(
            div()
                .id(id)
                .test_support()
                .role(Role::Article)
                .aria_label(SharedString::from(label))
                .max_w(relative(if is_touch { 0.84 } else { 0.74 }))
                .v_flex()
                .gap(px(10.))
                .px(px(14.))
                .py(px(10.))
                .rounded(px(14.))
                .rounded_br(px(4.))
                .when(is_touch, |this| this.px_4().rounded(px(18.)))
                .bg(palette(cx).selected)
                .children(images)
                .children(text),
        )
        .into_any_element()
}

fn turned_away(
    place: Place,
    message: &Message,
    offered: bool,
    cx: &mut Context<ChatView>,
) -> AnyElement {
    let again = message.clone();
    let resend = offered.then(|| {
        quiet_button(place.id("resend"), "Send again", cx).on_click(cx.listener(
            move |this, _, _, cx| {
                this.chats().clone().update(cx, |chats, cx| {
                    chats.send(place.chat, again.clone(), cx);
                });
            },
        ))
    });
    let note = note(cx)
        .min_h(px(24.))
        .child("Not accepted by the agent")
        .children(resend);
    div()
        .v_flex()
        .gap_1()
        .child(prompt(place, message, cx))
        .child(note)
        .into_any_element()
}

/// The line under a prompt.
fn note(cx: &App) -> Div {
    div()
        .h_flex()
        .justify_end()
        .gap_2()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
}

pub fn waiting(
    place: Place,
    waiting: &WaitingPrompt,
    has_started: bool,
    connected: bool,
    is_under_way: bool,
    cx: &mut Context<ChatView>,
) -> AnyElement {
    let id = waiting.id;
    let chat = place.chat;
    let message = waiting.message.clone();
    let queued = message.clone();
    let name = if has_started { "Discard" } else { "Edit" };
    let discard = quiet_button(place.id("discard"), name, cx).on_click(cx.listener(
        move |this, _, window, cx| {
            if !has_started {
                this.keep_as_draft(None, &message, window, cx);
            }

            this.chats().clone().update(cx, |chats, cx| {
                chats.discard(chat, id, cx);
            });
            this.write(window, cx);
        },
    ));
    let note = note(cx);
    let note = match &waiting.delivery {
        Delivery::Sending if !connected => note.child("Not sent yet").child(discard),
        Delivery::Sending | Delivery::Withdrawn => note.child("Sending"),
        Delivery::Queued => note
            .when(!is_under_way, |this| {
                let text = "Waiting for its turn";
                this.child(spoken(
                    div().child(text),
                    place.id("queued"),
                    Role::Label,
                    text,
                ))
            })
            .child(
                quiet_button(place.id("withdraw"), "Take back", cx).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.act(Action::Withdraw(chat, id, queued.clone()), window, cx);
                    },
                )),
            ),
        Delivery::Refused(message) => note
            .text_color(cx.theme().danger)
            .child(Icon::new(IconName::CircleAlert).small())
            .child(
                div()
                    .id(place.id("refused"))
                    .test_support()
                    .role(Role::Alert)
                    .aria_label(SharedString::from(format!("Not sent. {message}")))
                    .child(format!("Not sent. {message}")),
            )
            .child(
                quiet_button(place.id("again"), "Try again", cx).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.chats().clone().update(cx, |chats, cx| {
                            chats.send_again(chat, id, cx);
                        });
                        this.write(window, cx);
                    },
                )),
            )
            .child(discard),
    };

    div()
        .v_flex()
        .gap_1()
        .child(prompt(place, &waiting.message, cx))
        .child(note)
        .into_any_element()
}

fn markdown(place: Place, text: &str, cx: &App) -> AnyElement {
    let text = document(place.id("text"), text, cx);
    text.stream_fade(true).into_any_element()
}

/// Markdown that an agent wrote.
pub fn document(id: ElementId, text: &str, cx: &App) -> TextView {
    let mut code = StyleRefinement::default()
        .border_0()
        .rounded(px(10.))
        .px_4()
        .py(px(14.))
        .bg(palette(cx).code);
    let mut table = StyleRefinement::default().border_0().rounded_none();
    if touch::is_on(cx) {
        code = code.whitespace_nowrap();
        code.overflow.x = Some(Overflow::Scroll);
        table.overflow.x = Some(Overflow::Scroll);
    }

    TextView::markdown(id, text.to_owned())
        .style(TextViewStyle::default().code_block(code).table(table))
        .selectable(true)
        .code_block_actions(|block, _, _| {
            Clipboard::new("copy")
                .accessibility_label("Copy code")
                .tooltip("Copy code")
                .value(block.code())
        })
        .link(|link, _| opens_in_browser(&link.url).then(|| link.clone()))
        .link_tooltip(|url, window, cx| Tooltip::new(url.clone()).build(window, cx))
}

/// An agent's text is not trusted, and other addresses can open files or start
/// programs.
fn opens_in_browser(url: &str) -> bool {
    let scheme = url.split_once(':').map(|(scheme, _)| scheme);
    let mut allowed = ["https", "http", "mailto"].iter();
    allowed.any(|allowed| scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case(allowed)))
}

/// A line that shows or hides what is under it.
struct FoldLine {
    id: ElementId,
    /// Without one, the arrow comes first.
    icon: Option<AnyElement>,
    title: String,
    /// Shown after the title.
    state: Option<&'static str>,
    label: String,
    open: bool,
}

impl FoldLine {
    fn draw(
        self,
        fold: impl Fn(&mut ChatView, &mut Context<ChatView>) + 'static,
        cx: &mut Context<ChatView>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let chevron = if self.open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let chevron = Icon::new(chevron).size(px(14.)).into_any_element();
        let (first, last) = match self.icon {
            Some(icon) => (icon, Some(chevron)),
            None => (chevron, None),
        };
        let line = div()
            .id(self.id)
            .test_support()
            .role(Role::Button)
            .aria_label(SharedString::from(self.label))
            .aria_expanded(self.open)
            .focusable()
            .tab_index(0)
            .h_flex()
            .min_w_0()
            .gap(px(7.))
            .min_h(row(px(27.), cx))
            .px(px(6.))
            .ml(px(-6.))
            .rounded(px(7.))
            .cursor_pointer()
            .text_size(text(px(13.), cx))
            .text_color(colours.muted)
            .hover(|style| style.bg(colours.hover).text_color(colours.text))
            .child(first)
            .child(div().min_w_0().truncate().child(self.title))
            .children(self.state)
            .children(last)
            .on_click(cx.listener(move |this, _, _, cx| fold(this, cx)));
        div()
            .h_flex()
            .child(focus_line_inside(line, cx))
            .into_any_element()
    }
}

/// One line for all the finished steps between two messages.
pub fn steps(start: Place, summary: Summary, open: bool, cx: &mut Context<ChatView>) -> AnyElement {
    let icon = if summary.went_well {
        IconName::Check
    } else {
        IconName::TriangleAlert
    };
    FoldLine {
        id: start.id("steps"),
        icon: Some(Icon::new(icon).size(px(15.)).into_any_element()),
        label: summary.text.clone(),
        title: summary.text,
        state: None,
        open,
    }
    .draw(move |this, cx| this.fold_steps(start, cx), cx)
}

fn tool_call(place: Place, tool: &Tool, open: bool, cx: &mut Context<ChatView>) -> AnyElement {
    let icon = |name: IconName| Icon::new(name).size(px(15.));
    let (icon, state) = match tool.state {
        ToolState::Running => (Spinner::new().small().into_any_element(), "Running"),
        ToolState::Done => (icon(IconName::Check).into_any_element(), "Done"),
        ToolState::Failed => (
            icon(IconName::CircleX)
                .text_color(cx.theme().danger)
                .into_any_element(),
            "Failed",
        ),
        ToolState::Cancelled => (icon(IconName::Ban).into_any_element(), "Cancelled"),
        ToolState::Unknown => (
            icon(IconName::TriangleAlert).into_any_element(),
            "May not have finished",
        ),
    };
    let title = if tool.title.is_empty() {
        "Tool"
    } else {
        &tool.title
    };
    let is_plain = matches!(tool.state, ToolState::Running | ToolState::Done);
    let line = FoldLine {
        id: place.id("fold"),
        icon: Some(icon),
        title: title.to_owned(),
        state: (!is_plain).then_some(state),
        label: format!("{title}, {state}"),
        open,
    };
    let details = tool.details.iter().filter(|_| open);
    div()
        .v_flex()
        .gap_2()
        .child(line.draw(move |this, cx| this.fold(place, cx), cx))
        .children(show_details(place, details, cx))
        .into_any_element()
}

fn show_details<'a>(
    place: Place,
    details: impl Iterator<Item = &'a Detail>,
    cx: &App,
) -> Vec<AnyElement> {
    let shown = details.enumerate().map(|(number, detail)| {
        let id = place.id(&format!("detail-{number}"));
        match detail {
            Detail::Text(text) | Detail::Patch(text) => {
                spoken(code(text, cx), id, Role::Label, text.clone()).into_any_element()
            }
            Detail::Picture(picture) => {
                pictures(&id, std::slice::from_ref(picture), cx).into_any_element()
            }
        }
    });
    shown.collect()
}

fn code(text: &str, cx: &App) -> Div {
    div()
        .p_3()
        .rounded(px(10.))
        .bg(palette(cx).code)
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(code_size(cx))
        .child(text.to_owned())
}

fn ask(
    place: Place,
    question: &Question,
    open: bool,
    form: Option<Entity<Form>>,
    cx: &mut Context<ChatView>,
) -> AnyElement {
    let answer = match &question.answer {
        Answer::Open => None,
        Answer::Given(answer) => Some(answer.clone()),
        Answer::Closed => Some("Not answered".to_owned()),
    };
    let body = match answer {
        Some(answer) => div()
            .text_color(cx.theme().muted_foreground)
            .child(answer)
            .into_any_element(),
        None => controls(place, question, form, cx).into_any_element(),
    };
    let description = question.description.clone().map(|text| {
        let id = place.id("description");
        spoken(div().child(text.clone()), id, Role::Label, text)
    });
    div()
        .id(place.id("question"))
        .test_support()
        .role(Role::Group)
        .aria_label(SharedString::from(question.title.clone()))
        .v_flex()
        .gap_3()
        .p_4()
        .rounded(px(14.))
        .bg(cx.theme().muted)
        .child(div().font_semibold().child(question.title.clone()))
        .children(description)
        .children(question.call.as_ref().map(|it| call(place, it, open, cx)))
        .children(show_details(place, question.subject.iter(), cx))
        .child(body)
        .into_any_element()
}

fn call(place: Place, call: &Call, open: bool, cx: &mut Context<ChatView>) -> Div {
    let muted = palette(cx).muted;
    let title = call.title.clone();
    let title = title.map(|title| {
        let shown = div().text_color(muted).child(title.clone());
        spoken(shown, place.id("call"), Role::Label, title)
    });
    let input = call.input.as_ref().map(|input| {
        if input.fields.is_empty() {
            return spoken(
                code(&input.raw, cx),
                place.id("raw-text"),
                Role::Label,
                input.raw.clone(),
            )
            .into_any_element();
        }

        let fields = input.fields.iter().enumerate();
        let fields = fields.map(|(number, (name, value))| {
            div()
                .id(place.id(&format!("field-{number}")))
                .test_support()
                .role(Role::Label)
                .aria_label(SharedString::from(format!("{name}: {value}")))
                .flex()
                .items_start()
                .gap_3()
                .child(
                    div()
                        .flex_none()
                        .w(text(px(112.), cx))
                        .text_color(muted)
                        .child(name.clone()),
                )
                .child(div().flex_1().min_w_0().child(value.clone()))
        });
        let fields = div()
            .v_flex()
            .gap_1()
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(code_size(cx))
            .children(fields);
        let raw = FoldLine {
            id: place.id("raw"),
            icon: None,
            title: "Raw details".to_owned(),
            state: None,
            label: "Raw details".to_owned(),
            open,
        };
        div()
            .v_flex()
            .gap_2()
            .child(fields)
            .child(raw.draw(move |this, cx| this.fold(place, cx), cx))
            .when(open, |this| {
                let id = place.id("raw-text");
                this.child(spoken(
                    code(&input.raw, cx),
                    id,
                    Role::Label,
                    input.raw.clone(),
                ))
            })
            .into_any_element()
    });
    div().v_flex().gap_3().children(title).children(input)
}

fn controls(
    place: Place,
    question: &Question,
    form: Option<Entity<Form>>,
    cx: &mut Context<ChatView>,
) -> Div {
    let chat = place.chat;
    let request = question.request;
    let buttons = div().h_flex().flex_wrap().gap_2();
    let decline = touch::fill(quiet_button(place.id("decline"), "Decline", cx), cx);
    let decline = decline.on_click(cx.listener(move |this, _, window, cx| {
        this.answer(chat, request, form::decline(), window, cx);
    }));
    let shown = div().v_flex().gap_4();
    match (&question.ask, form) {
        (Ask::Choice(options), _) => {
            let choices = choices(place, request, options, cx);
            shown.child(buttons.justify_end().children(choices))
        }
        (Ask::Form(_), Some(form)) => {
            let filled = form.clone();
            let submit = touch::fill(main_button(place.id("submit"), "Submit", cx), cx);
            let submit = submit.on_click(cx.listener(move |this, _, window, cx| {
                let result = filled.update(cx, |form, cx| form.accept(window, cx));
                this.remeasure(place, cx);
                this.answer(chat, request, result, window, cx);
            }));
            shown
                .child(form)
                .child(buttons.child(submit).child(decline))
        }
        (Ask::Link(url), _) if opens_in_browser(url) => {
            let address = url.clone();
            let open = touch::fill(main_button(place.id("open"), "Open link", cx), cx);
            let open = open.on_click(cx.listener(move |this, _, window, cx| {
                cx.open_url(&address);
                this.answer(chat, request, form::accept_link(), window, cx);
            }));
            shown
                .child(div().min_w_0().child(url.clone()))
                .child(buttons.child(open).child(decline))
        }
        (Ask::Form(_) | Ask::Link(_) | Ask::Unknown, _) => shown
            .child("This version of the app cannot show what the agent asks for")
            .child(buttons.child(decline)),
    }
}

/// The answer for this time only with the others in a menu, and then the refusal.
fn choices(
    place: Place,
    request: Mark,
    options: &[PermissionOption],
    cx: &mut Context<ChatView>,
) -> Vec<AnyElement> {
    let mut others: Vec<&PermissionOption> = options.iter().collect();
    let mut take = |kind: PermissionOptionKind| {
        let found = others.iter().position(|option| option.kind == kind)?;
        Some(others.remove(found))
    };
    let allow = take(PermissionOptionKind::AllowOnce);
    let deny = take(PermissionOptionKind::RejectOnce);
    let is_allowed_once = allow.is_some();
    let first = allow.or_else(|| (!others.is_empty()).then(|| others.remove(0)));

    let chat = place.chat;
    let answering = |button: Button, option: &PermissionOption, cx: &mut Context<ChatView>| {
        let result = chosen(option);
        touch::fill(button, cx).on_click(cx.listener(move |this, _, window, cx| {
            this.answer(chat, request, result.clone(), window, cx);
        }))
    };
    let deny = deny.map(|deny| {
        let button = quiet_button(place.id("deny"), deny.name.clone(), cx);
        answering(button, deny, cx).into_any_element()
    });
    let first = first.map(|first| {
        let (id, name) = (place.id("allow"), first.name.clone());
        let button = if is_allowed_once {
            main_button(id, name, cx)
        } else {
            quiet_button(id, name, cx)
        };
        let first = answering(button, first, cx);
        if others.is_empty() {
            return first.into_any_element();
        }

        let all_allow = others.iter().all(|option| {
            matches!(
                option.kind,
                PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways
            )
        });
        let name = if all_allow {
            "More ways to allow"
        } else {
            "More answers"
        };
        let others = others.iter();
        let others: Vec<(SharedString, Option<RawJson>)> = others
            .map(|option| (option.name.clone().into(), chosen(option)))
            .collect();
        let view = cx.entity();
        let colours = *palette(cx);
        let (colour, hover, front) = if is_allowed_once {
            (colours.accent, colours.accent_hover, colours.on_accent)
        } else {
            (
                colours.dialog_button,
                colours.dialog_button_hover,
                colours.text,
            )
        };
        let more = filled_button(place.id("answers"), colour, hover, front, cx);
        if touch::is_on(cx) {
            let sheet = move |_: &App| {
                let entries = others.iter().map(|(name, result)| {
                    let (view, result) = (view.clone(), result.clone());
                    let entry = Entry::new(name.clone(), move |window, cx| {
                        view.update(cx, |this, cx| {
                            this.answer(chat, request, result.clone(), window, cx);
                        });
                    });
                    if all_allow {
                        entry.icon(Icon::new(IconName::Check))
                    } else {
                        entry
                    }
                });
                Sheet::new(name).entries(entries)
            };
            let more = more
                .h_auto()
                .min_h(touch::PRESSED)
                .w(px(44.))
                .rounded(px(12.))
                .rounded_l(px(4.))
                .icon(IconName::ChevronDown)
                .accessibility_label(name)
                .on_click(move |_, window, cx| touch::open_sheet(sheet.clone(), window, cx));
            return div()
                .h_flex()
                .flex_1()
                .items_stretch()
                .gap(px(2.))
                .child(first.rounded_r(px(4.)))
                .child(more)
                .into_any_element();
        }

        let menu = move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
            others
                .iter()
                .fold(menu.max_w(px(320.)), |menu, (name, result)| {
                    let (view, result) = (view.clone(), result.clone());
                    let (label, name) = (name.clone(), name.clone());
                    let item = PopupMenuItem::element(move |_, _| {
                        div().flex_1().min_w_0().py_1().child(name.clone())
                    });
                    let item = item.accessibility_label(label);
                    menu.item(item.on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| {
                            this.answer(chat, request, result.clone(), window, cx);
                        });
                    }))
                })
        };
        split_button(first, more, name, menu, cx).into_any_element()
    });
    first.into_iter().chain(deny).collect()
}

fn chosen(option: &PermissionOption) -> Option<RawJson> {
    let selected = SelectedPermissionOutcome::new(option.option_id.clone());
    let outcome = RequestPermissionOutcome::Selected(selected);
    RawJson::of(&RequestPermissionResponse::new(outcome)).ok()
}

fn tell(place: Place, notice: &Notice, chats: &Entity<Chats>, cx: &App) -> AnyElement {
    let (icon, text) = match notice {
        Notice::AgentChanged(harness) => {
            let name = chats.read(cx).harness_name(harness);
            (IconName::Bot, format!("Continued with {name}"))
        }
        Notice::ImagesLeftOut(count) => {
            let text = match count {
                1 => "The agent does not get 1 earlier image".to_owned(),
                _ => format!("The agent does not get {count} earlier images"),
            };
            (IconName::TriangleAlert, text)
        }
        Notice::FromApp(text) => (IconName::Info, text.clone()),
        Notice::Warning(detail) => (IconName::TriangleAlert, detail.clone()),
        Notice::Stopped => (IconName::Ban, "Stopped".to_owned()),
        Notice::CutShort { reason } => (IconName::TriangleAlert, format!("Cut short: {reason}")),
        Notice::OutOfUsage { resets_at: None } => {
            (IconName::TriangleAlert, "Usage limit reached".to_owned())
        }
        Notice::OutOfUsage {
            resets_at: Some(at),
        } => {
            let now = ZonedDateTime::now();
            let verb = if has_passed(at.0, &now) {
                "reset"
            } else {
                "resets"
            };
            let when = when(*at, &now, cx);
            let text = format!("Usage limit reached. It {verb} {when}");
            (IconName::TriangleAlert, text)
        }
        Notice::Failed { message } => (IconName::CircleAlert, message.clone()),
        Notice::AgentGone { cause, detail } => {
            let what = match cause {
                ExitCause::Stopped => "The agent was stopped",
                ExitCause::Crashed => "The agent stopped unexpectedly",
                ExitCause::Interrupted => "The agent was interrupted",
                ExitCause::SessionLost => "The agent lost this conversation",
                ExitCause::ModelNotOffered => "The agent does not offer this model",
                ExitCause::SignedOut => "The agent is signed out",
                ExitCause::NotInstalled => "The agent is not installed",
            };
            (IconName::CircleAlert, format!("{what}. {detail}"))
        }
    };
    notice_line(place, icon, text, cx)
}

fn shortened(place: Place, summary: &str, open: bool, cx: &mut Context<ChatView>) -> AnyElement {
    let title = "Chat shortened. View summary".to_owned();
    let line = FoldLine {
        id: place.id("fold"),
        icon: None,
        label: title.clone(),
        title,
        state: None,
        open,
    };
    div()
        .v_flex()
        .gap_2()
        .child(line.draw(move |this, cx| this.fold(place, cx), cx))
        .when(open, |this| {
            this.child(
                div()
                    .id(place.id("summary"))
                    .test_support()
                    .role(Role::Note)
                    .aria_label(SharedString::from(summary.to_owned()))
                    .pl(px(21.))
                    .child(markdown(place, summary, cx)),
            )
        })
        .into_any_element()
}

fn not_shortened(place: Place, reason: &str, cx: &App) -> AnyElement {
    let text = format!("Couldn’t shorten this chat because {reason}.");
    div()
        .id(place.id("not-shortened"))
        .test_support()
        .role(Role::Status)
        .aria_label(SharedString::from(text.clone()))
        .text_size(ui_appearance::text(px(13.), cx))
        .text_color(palette(cx).muted)
        .child(text)
        .into_any_element()
}

fn moved(
    place: Place,
    machine: &str,
    missing_files: &[String],
    open: bool,
    cx: &mut Context<ChatView>,
) -> AnyElement {
    let moved = format!("Moved to {machine}");
    let title = match missing_files.len() {
        0 => return notice_line(place, IconName::ArrowRight, moved, cx),
        1 => format!("{moved} without 1 file"),
        count => format!("{moved} without {count} files"),
    };
    let line = FoldLine {
        id: place.id("fold"),
        icon: Some(
            Icon::new(IconName::ArrowRight)
                .size(px(15.))
                .into_any_element(),
        ),
        label: title.clone(),
        title,
        state: None,
        open,
    };
    div()
        .v_flex()
        .gap_2()
        .child(line.draw(move |this, cx| this.fold(place, cx), cx))
        .when(open, |this| {
            let files = missing_files.join("\n");
            this.child(
                code(&files, cx)
                    .id(place.id("missing-files"))
                    .test_support()
                    .role(Role::Note)
                    .aria_label(SharedString::from(files)),
            )
        })
        .into_any_element()
}

/// "at 17:00 UTC" or "in 3 hours".
pub fn when(at: Timestamp, now: &ZonedDateTime, cx: &App) -> String {
    match appearance(cx).times {
        Times::Absolute => format!("at {}", absolute(at.0, now)),
        Times::Relative => moment(at.0, now, Times::Relative),
    }
}

fn notice_line(place: Place, icon: IconName, text: String, cx: &App) -> AnyElement {
    div()
        .id(place.id("notice"))
        .test_support()
        .role(Role::Note)
        .aria_label(SharedString::from(text.clone()))
        .h_flex()
        .justify_center()
        .gap_2()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(Icon::new(icon).small())
        .child(div().min_w_0().child(text))
        .into_any_element()
}
