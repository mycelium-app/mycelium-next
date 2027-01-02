//! The open chat, or the page where a new one is written.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    mem,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    rc::Rc,
    thread,
};

use gpui_kit::{
    component::{
        ActiveTheme, Icon, IconName, Sizable, Size, StyledExt, WindowExt,
        button::{Button, ButtonVariants},
        input::{InlineToken, InputContent, InputEvent, Textarea, TextareaState},
        live_region::LiveRegion,
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
        message_scroller::{MessageScroller, MessageScrollerState},
        progress::Progress,
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use jiff::ZonedDateTime;
use runtime_client::{Lost, Remedy};
use runtime_protocol::{
    account::Login,
    command::{ChatProgress, ChatSummary, HarnessState, ProgressAmount},
    git::Repository,
    id::{ChatId, GitToolId, GroupId, Mark, McpServerId, PolicyId, PromptId, RouteId},
    log::{AgentChoice, AgentStarting, ChatFolder, RouteChanged, Status},
    notifications::Request,
    raw::RawJson,
    settings::{Group, GroupPolicy, LimitChoices, PlaceChoice},
};
use ui_appearance::{
    AppearanceForm, FormDialog, Sizes, appearance, confirm_or, failure_notice, filled_button,
    group_symbol, group_tile, main_button, no_group_symbol, no_group_tile, palette, quiet_button,
    spoken, text, times::has_passed, typing_edge,
};

use crate::{
    attached::Attached,
    chats::{
        Action, Chat, ChatSetup, Chats, Link, Membership, NewPlace, PART, Problem, Refused,
        Replaced, TakenBack,
    },
    form::Form,
    images::{Message, Picture, pasted},
    menus,
    network::{self, Network},
    place::Setup,
    repository,
    rows::{self, Place, RowOf},
    steps::{self, Summary},
    touch::{self, Entry, Sheet},
    transcript::{Answer, Ask, Delivery, Item, Transcript},
};

/// The controls of gpui-component take their sizes from `text`: their own text is
/// 7/8 of it.
pub const SIZES: Sizes = Sizes {
    text: px(16.),
    code: px(12.5),
};
pub const TEXT: Pixels = px(14.);
const NEW_CHAT_WIDTH: Pixels = px(664.);
const PROGRESS_WIDTH: Pixels = px(340.);
/// Older messages are loaded once the list draws a row this close to its first one.
const NEAR_THE_TOP: usize = 10;

/// What an app adds to the view of its chats.
pub trait Host: 'static {
    /// The heading of the page where a new chat is written.
    fn new_title(&self) -> SharedString;

    /// What the empty message box says.
    fn placeholder(&self, chat: Option<ChatId>, cx: &App) -> SharedString;

    /// Where a new chat works. `None` if the app starts no chats here.
    fn place(&self, group: Option<GroupId>, cx: &App) -> Option<NewPlace>;

    /// The person put the link of a repository in a new message, or took it away.
    /// `false` if the app cannot use one.
    fn link_repository(&self, _: Option<Repository>, _: &mut App) -> bool {
        false
    }

    /// What else the person chooses for a new chat, before its group and route.
    fn choices(
        &self,
        group: Option<GroupId>,
        window: &mut Window,
        cx: &mut Context<ChatView>,
    ) -> Vec<AnyElement>;

    /// What stands between the messages and the message box.
    fn above_message_box(
        &self,
        chat: ChatId,
        window: &mut Window,
        cx: &mut Context<ChatView>,
    ) -> Vec<AnyElement>;

    /// What the app shows below a part of the chat, also while that is folded.
    fn below(&self, _: ChatId, _: &Item, _: &mut Context<ChatView>) -> Vec<AnyElement> {
        Vec::new()
    }

    /// What the app shows in the place of the messages.
    fn instead_of_messages(
        &self,
        _: ChatId,
        _: &mut Window,
        _: &mut Context<ChatView>,
    ) -> Option<AnyElement> {
        None
    }

    /// Limits the messages to the turn that has this prompt.
    fn only_turn(&self, _: ChatId, _: &App) -> Option<PromptId> {
        None
    }

    /// Whether the person can write in the chat.
    fn takes_messages(&self, _: ChatId, _: &App) -> bool {
        true
    }

    /// The chat this window has in front, which is none while the app shows
    /// something that is no chat.
    fn in_front(&self, chat: Option<ChatId>, _: &App) -> Option<ChatId> {
        chat
    }
}

/// How a row shows its part of what an agent did between two messages.
enum Steps {
    /// By itself.
    Apart,
    /// The line of the first one speaks for it.
    Hidden,
    /// Below a line for all that finished since the place, which may show them one by one.
    First(Place, Summary, bool),
}

/// Where the list last drew its rows.
#[derive(Default)]
struct Drawn {
    top: Pixels,
    /// The lower edge of each row.
    edges: HashMap<usize, Pixels>,
    /// Where the list was.
    at: ListOffset,
}

/// The row that was read while older ones came, which stays where it was until the person
/// scrolls.
struct Held {
    row: Mark,
    /// How far its lower edge is below the top of the list.
    edge: Pixels,
    /// Where the list was put for that.
    put: Option<ListOffset>,
}

/// Whether the open chat, or a new one, has a route to run on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HasRoute {
    /// Runtime has not said yet.
    Unknown,
    Yes,
    /// The person has to choose one.
    NotChosen,
    /// There are none to choose from.
    NoneToChoose,
}

pub struct ChatView {
    chats: Entity<Chats>,
    host: Rc<dyn Host>,
    input: Entity<TextareaState>,
    attached: Entity<Attached>,
    scroller: Entity<MessageScrollerState>,
    drawn: Rc<RefCell<Drawn>>,
    held_row: Option<Held>,
    /// The first entry that the list has, and what each of its items began with.
    listed: (Option<Mark>, Vec<Mark>),
    has_new_rows: bool,
    /// Where the list was when older messages were last asked for.
    asked_at: Option<ListOffset>,
    shown: Option<ChatId>,
    sought: Option<(ChatId, Mark)>,
    /// Whether the window is in front, as the platform last said.
    in_front: bool,
    /// What the server was last told: whether the connection was there, whether
    /// this window was in front, and the chat it showed.
    told: Option<(bool, bool, Option<ChatId>)>,
    /// The turn that the shown messages were last limited to.
    only_turn: Option<PromptId>,
    drafts: HashMap<Option<ChatId>, (InputContent, Entity<Attached>)>,
    /// The repository whose chip stands in the text of the new message.
    linked: Option<Repository>,
    /// The group of new chats.
    group: Option<GroupId>,
    /// The chosen route of new chats, and the part of it they are limited to.
    route: Option<(RouteId, Option<AgentChoice>)>,
    /// Where new chats run, unless the app names the machine.
    new_place: PlaceChoice,
    /// What new chats choose of what their policy offers.
    new_limits: LimitChoices,
    /// What a person needs to choose a route: the menu, or else the way to the settings.
    route_focus: FocusHandle,
    /// The message was sent, and goes out once it has a route.
    held: bool,
    settings_program: PathBuf,
    now: Rc<dyn Fn() -> ZonedDateTime>,
    unfolded: HashSet<(ChatId, RowOf)>,
    /// One of each finished steps in a row that are shown one by one.
    shown_steps: HashSet<(ChatId, RowOf)>,
    forms: HashMap<(ChatId, Mark), Entity<Form>>,
}

impl ChatView {
    /// `settings_program` is the app that changes the settings of Runtime. `now` is
    /// the clock and the time zone.
    pub fn new(
        chats: Entity<Chats>,
        host: Rc<dyn Host>,
        settings_program: PathBuf,
        now: Rc<dyn Fn() -> ZonedDateTime>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = host.placeholder(None, cx);
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(placeholder)
                .auto_grow(1, 8)
                .submit_on_enter(true)
        });
        cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
                InputEvent::Change => {
                    this.held = false;
                    this.follow_link(cx);
                    cx.notify();
                }
                _ => {}
            },
        )
        .detach();
        cx.observe_in(&chats, window, |this, _, window, cx| this.sync(window, cx))
            .detach();
        cx.subscribe_in(&chats, window, |this, _, refused: &Refused, window, cx| {
            this.show_refusal(refused.clone(), window, cx);
        })
        .detach();
        cx.subscribe_in(&chats, window, |this, _, taken: &TakenBack, window, cx| {
            this.keep_as_draft(Some(taken.chat), &taken.message, window, cx);
        })
        .detach();
        cx.subscribe(&chats, |this, _, Replaced { chat, new }: &Replaced, _| {
            if this.shown == Some(*chat) {
                this.shown = Some(*new);
            }

            if let Some(draft) = this.drafts.remove(&Some(*chat)) {
                this.drafts.insert(Some(*new), draft);
            }
        })
        .detach();
        cx.subscribe_in(&chats, window, |_, _, problem: &Problem, window, cx| {
            show_problem(problem.clone(), window, cx);
        })
        .detach();
        if !touch::is_on(cx) {
            input.update(cx, |input, cx| input.focus(window, cx));
        }

        cx.observe_window_activation(window, |this, window, cx| {
            this.in_front = window.is_window_active();
            if this.in_front {
                this.chats.update(cx, Chats::check_agents_again);
            }

            this.tell_in_front(cx);
        })
        .detach();

        let attached = Self::watched(cx.new(|_| Attached::default()), window, cx);
        Self {
            chats,
            host,
            input,
            attached,
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            drawn: Rc::default(),
            held_row: None,
            listed: (None, Vec::new()),
            has_new_rows: false,
            asked_at: None,
            shown: None,
            sought: None,
            in_front: window.is_window_active(),
            told: None,
            only_turn: None,
            drafts: HashMap::new(),
            linked: None,
            group: None,
            route: None,
            new_place: PlaceChoice::default(),
            new_limits: LimitChoices::default(),
            route_focus: cx.focus_handle(),
            held: false,
            settings_program,
            now,
            unfolded: HashSet::new(),
            shown_steps: HashSet::new(),
            forms: HashMap::new(),
        }
    }

    pub fn chats(&self) -> &Entity<Chats> {
        &self.chats
    }

    /// Does it, and leaves the cursor in the message box, because the control
    /// that asked for it goes away.
    pub fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        self.chats.update(cx, |chats, cx| chats.act(action, cx));
        self.write(window, cx);
    }

    pub fn fold(&mut self, place: Place, cx: &mut Context<Self>) {
        let row = (place.chat, place.of);
        if !self.unfolded.remove(&row) {
            self.unfolded.insert(row);
        }

        self.remeasure(place, cx);
    }

    /// Shows the finished steps from `start` one by one, or as one line again.
    pub fn fold_steps(&mut self, start: Place, cx: &mut Context<Self>) {
        let chats = self.chats.read(cx);
        let transcript = chats.chat(start.chat).map(|chat| &chat.transcript);
        let steps = transcript.and_then(|transcript| {
            let steps = steps::around(transcript.items(), start.index)?;
            let of = transcript.origins()[steps.clone()].iter();
            let of: Vec<_> = of
                .map(|origin| (start.chat, RowOf::Entry(*origin)))
                .collect();
            Some((steps, of))
        });
        if let Some((steps, of)) = steps {
            let was_shown = of.iter().any(|step| self.shown_steps.contains(step));
            self.shown_steps.retain(|step| !of.contains(step));
            if !was_shown {
                self.shown_steps.insert((start.chat, start.of));
            }

            self.scroller
                .update(cx, |scroller, cx| scroller.remeasure_items(steps, cx));
        }

        cx.notify();
    }

    /// Call it when a row may have changed height.
    pub fn remeasure(&mut self, place: Place, cx: &mut Context<Self>) {
        if self.shown == Some(place.chat) {
            self.scroller.update(cx, |scroller, cx| {
                scroller.remeasure_items(place.index..place.index + 1, cx);
            });
        }

        cx.notify();
    }

    /// Without a result there is nothing to answer yet.
    pub fn answer(
        &mut self,
        chat: ChatId,
        request: Mark,
        result: Option<RawJson>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(result) = result {
            self.act(Action::Answer(chat, request, result), window, cx);
        }
    }

    /// What the agent of a chat asks, to answer it in another place than the chat.
    /// Empty until the chat is watched.
    pub fn open_questions(
        &mut self,
        chat: ChatId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let transcript = self.chats.read(cx).chat(chat).map(|chat| &chat.transcript);
        let is_open = |item: &Item| match item {
            Item::Question(question) => question.answer == Answer::Open,
            _ => false,
        };
        let items = transcript.into_iter().flat_map(|transcript| {
            let origins = transcript.origins().iter().copied();
            origins.zip(transcript.items()).enumerate()
        });
        let questions: Vec<_> = items
            .filter(|(_, (_, item))| is_open(item))
            .map(|(index, (origin, item))| (index, RowOf::Entry(origin), item.clone()))
            .collect();
        questions
            .into_iter()
            .map(|(index, of, item)| {
                let form = self.form(chat, &item, window, cx);
                let place = Place { chat, index, of };
                let open = self.unfolded.contains(&(chat, of));
                rows::item(place, &item, open, form, &self.chats.clone(), cx)
            })
            .collect()
    }

    /// Puts the cursor in the message box, unless that brings up the keyboard of a phone.
    pub fn write(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !touch::is_on(cx) {
            self.start_typing(window, cx);
        }
    }

    /// Puts the cursor in the message box, also on a phone.
    pub fn start_typing(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Opens a chat with the message that began in this entry at the top. A chat
    /// that does not have it stays at its end.
    pub fn open_at(
        &mut self,
        chat: ChatId,
        entry: Mark,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sought = Some((chat, entry));
        self.chats.update(cx, |chats, cx| chats.open(chat, cx));
        self.write(window, cx);
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_owned();
        let attached = self.attached.read(cx);
        let message = Message {
            text,
            images: attached.ready(),
        };
        if attached.is_preparing() {
            self.held = true;
            cx.notify();
            return;
        }

        if message.is_empty() || self.image_problem(cx).is_some() {
            return;
        }

        let current = self.chats.read(cx).current();
        if let Some(chat) = current.filter(|_| self.can_send(cx)) {
            self.chats
                .update(cx, |chats, cx| chats.send(chat, message, cx));
        } else if let Some(new) = self.new_chat(cx).filter(|_| current.is_none()) {
            self.chats
                .update(cx, |chats, cx| chats.send_first(message, new, cx));
            self.follow_group();
        } else if current.is_none() && self.host.place(self.group(cx), cx).is_none() {
            return;
        } else {
            let has_route = self.has_route(cx);
            self.held = has_route != HasRoute::NoneToChoose;
            if has_route != HasRoute::Unknown {
                self.route_focus.focus(window, cx);
            }

            cx.notify();
            return;
        }

        self.held = false;
        self.sought = None;
        let none = cx.new(|_| Attached::default());
        self.set_draft((InputContent::new(""), none), window, cx);
        self.scroller
            .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
    }

    /// Sends the message that waits for these images once they are ready.
    fn watched(
        attached: Entity<Attached>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Attached> {
        cx.observe_in(&attached, window, |this, attached, window, cx| {
            if attached == this.attached {
                this.send_held(window, cx);
                cx.notify();
            }
        })
        .detach();
        attached
    }

    fn send_held(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_settled = self.can_send(cx) || self.has_route(cx) == HasRoute::NoneToChoose;
        if self.held && is_settled && !self.attached.read(cx).is_preparing() {
            self.held = false;
            self.send(window, cx);
        }
    }

    /// Takes the images of a paste, or the link of a repository as a chip in the
    /// text. Anything else is left to the text field.
    fn paste(
        &mut self,
        clipboard: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let images = pasted(clipboard);
        let is_taken = !images.is_empty();
        if is_taken {
            self.held = false;
            self.attached
                .update(cx, |attached, cx| attached.add(images, cx));
            return true;
        }

        if self.shown.is_some() || self.linked.is_some() {
            return false;
        }

        let text = clipboard.text();
        let network = self.network(cx);
        let group = self.group(cx);
        let repository = text
            .as_deref()
            .zip(network)
            .and_then(|(text, network)| network.repository_at(group, text));
        let Some(repository) = repository else {
            return false;
        };
        let Ok(id) = RawJson::of(&repository) else {
            return false;
        };
        if !self.host.link_repository(Some(repository.clone()), cx) {
            return false;
        }

        let text = text.unwrap_or_default();
        let label = repository::full_name(&repository);
        let token = InlineToken::new(id.as_str().to_owned(), text.trim()).with_label(label);
        let inserted = self
            .input
            .update(cx, |input, cx| input.replace_with_token(token, window, cx));
        if inserted.is_err() {
            self.host.link_repository(None, cx);
            return false;
        }

        self.linked = Some(repository);
        true
    }

    /// Reads the repository that the chip in the new message stands for, and tells the
    /// host when it is gone or another one.
    fn follow_link(&mut self, cx: &mut Context<Self>) {
        if self.shown.is_some() {
            return;
        }

        let linked = self.input.read(cx).tokens().first().and_then(|span| {
            let id = span.token().id();
            serde_json::from_str::<Repository>(id.as_ref()).ok()
        });
        if linked == self.linked {
            return;
        }

        self.linked = linked.clone();
        self.host.link_repository(linked, cx);
    }

    /// Leaves the chip in the new message as plain text when the person chose to work
    /// in something else than its repository.
    pub fn follow_place(&mut self, cx: &mut Context<Self>) {
        let Some(linked) = self.linked.clone() else {
            return;
        };

        if self.shown.is_some() || self.network(cx).is_none() {
            return;
        }

        let Some(place) = self.host.place(self.group(cx), cx) else {
            return;
        };

        if place.repository.as_ref() == Some(&linked) {
            return;
        }

        let text = self.input.read(cx).value();
        let is_plain = self.input.update(cx, |input, cx| {
            input.set_tokens(InputContent::new(text), cx)
        });
        if is_plain.is_ok() {
            self.linked = None;
        }
    }

    /// Lets the person choose images from their files. They go to the message that
    /// is written now, also if another chat is opened meanwhile. If it was sent, they go to
    /// the one that is written then.
    fn choose_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let attached = self.attached.clone();
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let (images, problems) = match chosen.await {
                Ok(Ok(Some(paths))) => {
                    let read = cx.background_spawn(async move {
                        let images = paths.iter().map(|path| Picture::open(path));
                        images.partition::<Vec<_>, _>(Result::is_ok)
                    });
                    read.await
                }
                Ok(Err(error)) => (Vec::new(), vec![Err(error.to_string())]),
                Ok(Ok(None)) | Err(_) => return,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let images: Vec<_> = images.into_iter().flatten().collect();
                if !images.is_empty() {
                    this.held = false;
                    let mut drafts = this.drafts.values();
                    let is_unsent = attached == this.attached
                        || drafts.any(|(_, attached_there)| attached == *attached_there);
                    let attached = if is_unsent {
                        attached
                    } else {
                        this.attached.clone()
                    };
                    attached.update(cx, |attached, cx| attached.add(images, cx));
                }

                for message in problems.into_iter().filter_map(Result::err) {
                    let title = "The image was not attached".to_owned();
                    show_problem(Problem { title, message }, window, cx);
                }

                this.input.update(cx, |input, cx| input.focus(window, cx));
            });
        })
        .detach();
    }

    fn image_problem(&self, cx: &App) -> Option<String> {
        let text = self.input.read(cx).value();
        let chats = self.chats.read(cx);
        let chat = chats.current().and_then(|chat| chats.chat(chat));
        let agent = chat.and_then(|chat| {
            let is_kept = chat.next_route() == chat.transcript.last_route();
            chat.transcript.agent().filter(|_| is_kept)
        });
        let refused_by = if let Some(agent) = agent {
            let known = chats.login(&login_of(agent));
            known
                .filter(|known| !known.takes_images)
                .map(|known| known.name.as_str())
        } else {
            let chosen = match chat {
                Some(chat) => chat.next_route().and_then(|next| next.agent.clone()),
                None => self.new_chat(cx).and_then(|new| new.agent),
            };
            chosen.and_then(|agent| {
                let known = chats.harnesses().into_iter().flatten();
                let mut known = known.filter(|known| known.harness == agent.harness);
                let first = known.next()?;
                let refuses = !first.takes_images && known.all(|known| !known.takes_images);
                refuses.then_some(first.name.as_str())
            })
        };
        self.attached.read(cx).problem(&text, refused_by)
    }

    fn set_draft(
        &mut self,
        (text, attached): (InputContent, Entity<Attached>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attached = Self::watched(attached, window, cx);
        self.input
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.follow_link(cx);
    }

    /// Puts a message back where those of the chat are written, or new chats, above
    /// what is written there now.
    pub fn keep_as_draft(
        &mut self,
        chat: Option<ChatId>,
        message: &Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_shown = self.shown == chat;
        let (draft, attached) = if is_shown {
            self.held = false;
            (self.input.read(cx).content(), self.attached.clone())
        } else {
            let draft = self.drafts.remove(&chat);
            draft.unwrap_or_else(|| (InputContent::new(""), cx.new(|_| Attached::default())))
        };
        attached.update(cx, |attached, cx| attached.add(message.images.clone(), cx));
        let text = [message.text.as_str(), draft.text().trim()];
        let text = text.into_iter().filter(|text| !text.is_empty());
        let text = text.collect::<Vec<_>>().join("\n\n");
        if is_shown {
            self.input
                .update(cx, |input, cx| input.set_value(text, window, cx));
            self.follow_link(cx);
        } else {
            self.drafts
                .insert(chat, (InputContent::new(text), attached));
        }
    }

    /// How a new chat would start now. `None` if it has to wait.
    fn new_chat(&self, cx: &App) -> Option<ChatSetup> {
        let (route, agent) = self.route(cx)?;
        let group = self.group(cx);
        let mut place = self.host.place(group, cx)?;
        let network = self.network(cx)?;
        let sandbox = network.sandbox(group, &place.folder, &self.new_place, &self.new_limits)?;
        place.machine = place.machine.or_else(|| self.new_place.machine.clone());
        Some(ChatSetup {
            group,
            route,
            agent,
            place,
            policy: self.new_place.policy,
            limits: sandbox.choices,
        })
    }

    /// Leaves the machine and the sandbox of the next new chat to its group.
    fn follow_group(&mut self) {
        self.new_place = PlaceChoice::default();
        self.new_limits = LimitChoices::default();
    }

    /// Changes where a chat runs, or new ones.
    pub fn set_place(
        &mut self,
        chat: Option<ChatId>,
        place: PlaceChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = chat {
            self.act(Action::ChangePlace(chat, place), window, cx);
            return;
        }

        self.new_place = place;
        self.write(window, cx);
        cx.notify();
    }

    /// Changes all that a chat chooses of its limits, or new ones.
    pub fn set_limits(
        &mut self,
        chat: Option<ChatId>,
        limits: LimitChoices,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = chat {
            self.act(Action::ChangeLimits(chat, limits), window, cx);
            return;
        }

        self.new_limits = limits;
        self.write(window, cx);
        cx.notify();
    }

    /// Runtime says itself what is wrong with a route that a chat has lost. A chat
    /// that never had one gets one here first.
    fn can_send(&self, cx: &App) -> bool {
        let chats = self.chats.read(cx);
        let Some(chat) = chats.current() else {
            return self.new_chat(cx).is_some();
        };

        let next = chats.chat(chat).and_then(Chat::next_route);
        let had_route = next.is_none_or(|next| next.route.is_some());
        had_route || self.has_route(cx) == HasRoute::Yes
    }

    fn has_route(&self, cx: &App) -> HasRoute {
        let chats = self.chats.read(cx);
        let current = chats.current();
        let group = match current {
            Some(chat) => {
                let is_known = chats.chat(chat).and_then(Chat::next_route).is_some();
                let Some(summary) = chats.summary(chat).filter(|_| is_known) else {
                    return HasRoute::Unknown;
                };
                summary.group
            }
            None => self.group(cx),
        };
        let chosen = match current {
            Some(chat) => self.route_of(chat, cx),
            None => self.route(cx),
        };
        match chats.network() {
            Membership::Unknown => HasRoute::Unknown,
            _ if chosen.is_some() => HasRoute::Yes,
            Membership::In(network) if !network.routes_of(group).is_empty() => HasRoute::NotChosen,
            Membership::Alone | Membership::In(_) => HasRoute::NoneToChoose,
        }
    }

    pub fn network<'a>(&self, cx: &'a App) -> Option<&'a Network> {
        match self.chats.read(cx).network() {
            Membership::In(network) => Some(network),
            Membership::Unknown | Membership::Alone => None,
        }
    }

    /// The chosen group for as long as it exists, or else No Group.
    fn group(&self, cx: &App) -> Option<GroupId> {
        let network = self.network(cx)?;
        network.group(self.group).and(self.group)
    }

    /// The chosen route for as long as the group may use it, or else its default.
    fn route(&self, cx: &App) -> Option<(RouteId, Option<AgentChoice>)> {
        let network = self.network(cx)?;
        let group = self.group(cx);
        let chosen = self.route.clone();
        let chosen = chosen.filter(|(route, only)| network.allows(group, *route, only.as_ref()));
        chosen.or_else(|| Some((network.default_route(group)?, None)))
    }

    /// The route that the chat uses next, for as long as its group may use it.
    fn route_of(&self, chat: ChatId, cx: &App) -> Option<(RouteId, Option<AgentChoice>)> {
        let chats = self.chats.read(cx);
        let network = self.network(cx)?;
        let group = chats.summary(chat)?.group;
        let next = chats.chat(chat)?.next_route()?;
        let route = next.route.or_else(|| network.default_route(group))?;
        let is_allowed = network.allows(group, route, next.agent.as_ref());
        is_allowed.then(|| (route, next.agent.clone()))
    }

    /// Shows a page of the app that changes the settings of Runtime.
    pub fn open_settings(&mut self, page: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.start_settings(&[page], window, cx);
    }

    /// Shows the policy of a chat there, or all of them if it follows none of these.
    pub fn open_policy(&mut self, chat: ChatId, window: &mut Window, cx: &mut Context<Self>) {
        let policy = self.policy_of(chat, cx).map(|policy| policy.to_string());
        let arguments = ["policies"].into_iter().chain(policy.as_deref());
        let arguments: Vec<&str> = arguments.collect();
        self.start_settings(&arguments, window, cx);
    }

    /// Shows an MCP server there, or all of them.
    pub fn open_mcp_server(
        &mut self,
        server: Option<McpServerId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let server = server.map(|server| server.to_string());
        let arguments = ["mcp"].into_iter().chain(server.as_deref());
        let arguments: Vec<&str> = arguments.collect();
        self.start_settings(&arguments, window, cx);
    }

    /// Shows a Git server there.
    pub fn open_git_tool(&mut self, tool: GitToolId, window: &mut Window, cx: &mut Context<Self>) {
        let tool = tool.to_string();
        self.start_settings(&["tools", &tool], window, cx);
    }

    fn policy_of(&self, chat: ChatId, cx: &App) -> Option<PolicyId> {
        let summary = self.chats.read(cx).summary(chat)?;
        let of_group = || {
            let group = self.network(cx)?.group(summary.group)?;
            Some(match summary.folder {
                ChatFolder::Chosen(_) => group.folder_policy,
                ChatFolder::Throwaway => group.throwaway_policy,
            })
        };
        match summary.place.policy.or_else(of_group)? {
            GroupPolicy::Policy(policy) => Some(policy),
            GroupPolicy::Isolated | GroupPolicy::None => None,
        }
    }

    /// Opens the sign-in to this login in the app that changes the settings.
    fn sign_in(&mut self, login: &Login, window: &mut Window, cx: &mut Context<Self>) {
        let login = serde_json::to_string(login).expect("a login is always valid JSON");
        self.start_settings(&["sign-in", &login], window, cx);
    }

    fn start_settings(&mut self, arguments: &[&str], window: &mut Window, cx: &mut Context<Self>) {
        let started = Command::new(&self.settings_program)
            .args(arguments)
            .stdin(Stdio::null())
            .process_group(0)
            .spawn();
        match started {
            Ok(mut app) => drop(thread::spawn(move || app.wait())),
            Err(error) => {
                let program = self.settings_program.display();
                let problem = Problem {
                    title: "The settings did not open".to_owned(),
                    message: format!("{program} could not start: {error}"),
                };
                show_problem(problem, window, cx);
            }
        }
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.chats.read(cx).current();
        if current != self.shown {
            let draft = self.input.read(cx).content();
            let draft = (draft, self.attached.clone());
            self.drafts.insert(self.shown, draft);
            self.shown = current;
            self.held = false;
            let draft = self.drafts.remove(&current);
            let draft =
                draft.unwrap_or_else(|| (InputContent::new(""), cx.new(|_| Attached::default())));
            self.set_draft(draft, window, cx);
            let placeholder = self.host.placeholder(current, cx);
            self.input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx);
            });
            let count = self.row_count(cx);
            self.scroller = cx.new(|cx| MessageScrollerState::new(count, cx));
            self.drawn = Rc::default();
            self.held_row = None;
            self.asked_at = None;
            self.note_listed(cx);
        } else {
            self.has_new_rows = true;
            if self.sought.is_some() {
                self.list_rows(cx);
            }
        }

        self.seek(cx);
        let network = self.network(cx);
        if network.is_some_and(|network| network.group(self.group).is_none()) {
            self.group = None;
            self.follow_group();
            self.held = false;
        }

        self.send_held(window, cx);
        self.follow_place(cx);
        self.tell_in_front(cx);
        cx.notify();
    }

    /// Gives the list the rows of the chat. Drawing follows at once, because the list counts a
    /// swipe from the rows that it drew last.
    fn list_rows(&mut self, cx: &mut Context<Self>) {
        let has_new_rows = mem::take(&mut self.has_new_rows);
        let Some(chat) = self.shown.filter(|_| has_new_rows) else {
            return;
        };

        self.put_older_rows(cx);
        let count = self.row_count(cx);
        let changed = self.chats.update(cx, |chats, _| chats.take_changed(chat));
        let first_waiting = self.item_count(cx);
        let from = changed
            .first()
            .map_or(first_waiting, |first| (*first).min(first_waiting));
        let known = self.chats.read(cx).chat(chat);
        let from = known.map_or(from, |known| {
            steps::start_before(known.transcript.items(), from)
        });
        self.scroller.update(cx, |scroller, cx| {
            let before = scroller.item_count();
            if count > before {
                scroller.append(count - before, cx);
            } else if count < before {
                scroller.splice(count..before, 0, cx);
            }

            if from < count {
                scroller.remeasure_items(from..count, cx);
            }
        });
        self.note_listed(cx);
    }

    fn note_listed(&mut self, cx: &App) {
        let chat = self.shown.and_then(|chat| self.chats.read(cx).chat(chat));
        self.listed = chat.map_or_else(Default::default, |chat| {
            let transcript = &chat.transcript;
            (transcript.first(), transcript.origins().to_vec())
        });
    }

    /// Gives the list the rows that came before those it has. What the person reads stays
    /// where it is.
    fn put_older_rows(&mut self, cx: &mut Context<Self>) {
        let chats = self.chats.read(cx);
        let chat = self.shown.and_then(|chat| chats.chat(chat));
        let (Some(chat), (Some(first), listed)) = (chat, &self.listed) else {
            return;
        };

        let origins = chat.transcript.origins();
        let has_older = chat
            .transcript
            .first()
            .is_some_and(|now| now.position < first.position);
        if !has_older {
            return;
        }

        let now: HashMap<Mark, usize> = (0..).zip(origins).map(|(at, row)| (*row, at)).collect();
        let mut kept: Vec<(usize, usize)> = Vec::new();
        for (was, row) in listed.iter().enumerate() {
            let at = now.get(row).copied();
            let in_order = at.filter(|at| kept.last().is_none_or(|(_, before)| before < at));
            kept.extend(in_order.map(|at| (was, at)));
        }

        let starts = [None].into_iter().chain(kept.iter().map(|row| Some(*row)));
        let gaps: Vec<_> = starts
            .zip(&kept)
            .map(|(before, (was, at))| match before {
                Some((was_before, at_before)) => (was_before + 1..*was, at - at_before - 1),
                None => (0..*was, *at),
            })
            .collect();
        let boundary = kept.first().map_or(0, |(_, at)| *at);
        let steps = steps::around(chat.transcript.items(), boundary);
        let scroller = self.scroller.read(cx);
        let now = scroller.logical_scroll_top();
        let top = now.item_ix;
        let drawn = self.drawn.take();
        let edge = drawn.edges.get(&top).filter(|_| drawn.at == now);
        let edge = edge.map(|edge| *edge - drawn.top);
        let read = listed.get(top).copied().zip(edge);
        if scroller.is_following_tail() {
            self.held_row = None;
        } else if let Some((row, edge)) = read {
            let put = None;
            self.held_row = Some(Held { row, edge, put });
        }

        self.scroller.update(cx, |scroller, cx| {
            for (gone, added) in gaps.into_iter().rev() {
                if !gone.is_empty() || added > 0 {
                    scroller.splice(gone, added, cx);
                }
            }

            if let Some(steps) = steps {
                scroller.remeasure_items(steps.start..steps.end.min(scroller.item_count()), cx);
            }
        });
    }

    /// Puts the row that is being read back to where it was, before the list is laid out.
    /// What is above it may have any height.
    fn hold_row(
        &mut self,
        chat: ChatId,
        list: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drawn.borrow_mut().top = list.top();
        let scroller = self.scroller.read(cx);
        let top = scroller.logical_scroll_top().item_ix;
        let is_near_the_top = top < 2 * NEAR_THE_TOP && !scroller.is_following_tail();
        if is_near_the_top && self.only_turn.is_none() {
            cx.defer_in(window, move |this, _, cx| this.read_earlier(chat, PART, cx));
        }

        let Some(held) = self.held_row.take() else {
            return;
        };

        let scroller = self.scroller.read(cx);
        let now = scroller.logical_scroll_top();
        let has_scrolled = held.put.is_some_and(|put| put != now);
        let transcript = self.chats.read(cx).chat(chat).map(|chat| &chat.transcript);
        let row = transcript.and_then(|transcript| {
            let mut origins = transcript.origins().iter();
            origins.position(|origin| *origin == held.row)
        });
        let Some(row) = row.filter(|_| !has_scrolled && !scroller.is_following_tail()) else {
            return;
        };

        let width = size(list.size.width.into(), AvailableSpace::MinContent);
        let mut item_ix = row + 1;
        let mut above = px(0.);
        while above < held.edge && item_ix > 0 {
            item_ix -= 1;
            let content = self.framed_row(chat, item_ix, window, cx);
            let is_first = item_ix == 0;
            let mut content = div()
                .w_full()
                .when(is_first, |this| this.pt_2())
                .child(div().w_full().min_w_0().px_3().child(content))
                .into_any_element();
            above += content.layout_as_root(width, window, cx).height;
        }

        let put = ListOffset {
            item_ix,
            offset_in_item: (above - held.edge).max(px(0.)),
        };
        if put != now {
            self.scroller
                .update(cx, |scroller, cx| scroller.scroll_to_offset(put, cx));
        }

        self.held_row = Some(Held {
            put: Some(put),
            ..held
        });
    }

    /// Loads what is older than the first row, if the person may soon see that.
    fn read_earlier(&mut self, chat: ChatId, count: u32, cx: &mut Context<Self>) {
        let chats = self.chats.read(cx);
        let known = chats.chat(chat).filter(|_| self.shown == Some(chat));
        let Some(known) = known.filter(|known| known.earlier_than().is_some()) else {
            return;
        };

        let at = self.scroller.read(cx).logical_scroll_top();
        if known.is_unreadable() && self.asked_at == Some(at) {
            return;
        }

        self.asked_at = Some(at);
        self.chats.update(cx, |chats, cx| {
            chats.read_earlier(chat, count, None, cx);
        });
    }

    fn seek(&mut self, cx: &mut Context<Self>) {
        let Some((sought, entry)) = self.sought else {
            return;
        };

        let chats = self.chats.read(cx);
        let chat = chats.chat(sought).filter(|_| self.shown == Some(sought));
        let Some(chat) = chat else {
            self.sought = None;
            return;
        };

        let row = chat.transcript.row_of(entry);
        let first = chat.transcript.earlier_than();
        let is_older = first.is_some_and(|first| entry.position < first.position);
        if row.is_none() && is_older && !chat.is_unreadable() {
            self.chats.update(cx, |chats, cx| {
                chats.read_earlier(sought, PART, Some(entry), cx);
            });
            return;
        }

        if chat.has_history() {
            self.sought = None;
        }

        if let Some(row) = row {
            self.held_row = None;
            self.scroller.update(cx, |scroller, cx| {
                scroller.scroll_to_item(row, cx);
            });
        }
    }

    /// Tells the server what this window has in front, so that it does not tell
    /// the person about that chat. Says it again once the connection is back,
    /// because the server keeps nothing of a connection that ended. A chat that
    /// was just opened is told once this view shows it.
    pub fn tell_in_front(&mut self, cx: &mut Context<Self>) {
        if self.chats.read(cx).current() != self.shown {
            return;
        }

        let chat = self.host.in_front(self.shown, cx);
        let is_connected = *self.chats.read(cx).link() == Link::Connected;
        let told = (is_connected, self.in_front, chat);
        if self.told == Some(told) {
            return;
        }

        let was_in_front = matches!(self.told, Some((true, true, _)));
        self.told = Some(told);
        if !is_connected || !(self.in_front || was_in_front) {
            return;
        }

        let request = match self.in_front {
            true => Request::InFront { chat },
            false => Request::NotInFront,
        };
        let command = runtime_protocol::command::Command::Notifications(request);
        drop(self.chats.read(cx).connection().request(command));
    }

    fn item_count(&self, cx: &App) -> usize {
        let chats = self.chats.read(cx);
        let chat = chats.current().and_then(|chat| chats.chat(chat));
        chat.map_or(0, |chat| chat.transcript.items().len())
    }

    fn row_count(&self, cx: &App) -> usize {
        let chats = self.chats.read(cx);
        let chat = chats.current().and_then(|chat| chats.chat(chat));
        chat.map_or(0, |chat| {
            let waiting = chat.transcript.waiting().iter();
            let shown = waiting.filter(|prompt| prompt.delivery != Delivery::Withdrawn);
            chat.transcript.items().len() + shown.count()
        })
    }

    /// A row in the width that the person chose, with the space below it.
    fn framed_row(
        &mut self,
        chat: ChatId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let row = self.row(chat, index, window, cx);
        let widest = appearance(cx).chat_width.widest();
        div().h_flex().justify_center().children(row.map(|row| {
            div()
                .w_full()
                .min_w_0()
                .when_some(widest, Styled::max_w)
                .pb_4()
                .child(row)
        }))
    }

    fn row(
        &mut self,
        chat: ChatId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let chats = self.chats.read(cx);
        let transcript = &chats.chat(chat)?.transcript;
        let items = transcript.items();
        let only = self.only_turn;
        let is_left_out = only.is_some_and(|only| {
            let turn = transcript.turn(only);
            index < items.len() && turn.is_none_or(|turn| !turn.contains(&index))
        });
        if is_left_out {
            return None;
        }

        if index < NEAR_THE_TOP && only.is_none() && transcript.earlier_than().is_some() {
            cx.defer_in(window, move |this, _, cx| this.read_earlier(chat, PART, cx));
        }

        let chats = self.chats.read(cx);
        let transcript = &chats.chat(chat)?.transcript;
        let items = transcript.items();
        if let Some(item) = items.get(index).cloned() {
            let of = RowOf::Entry(transcript.origins()[index]);
            let place = Place { chat, index, of };
            let open = self.unfolded.contains(&(chat, of));
            let (line, is_shown) = match self.steps_at(place, transcript) {
                Steps::Apart => (None, true),
                Steps::Hidden => (None, false),
                Steps::First(start, summary, shown) => {
                    (Some(rows::steps(start, summary, shown, cx)), shown)
                }
            };
            let below = self.host.clone().below(chat, &item, cx);
            let below = (!below.is_empty()).then(|| {
                let below = div().v_flex().gap_2().pt_2().children(below);
                below.into_any_element()
            });
            let item = is_shown.then(|| {
                let form = self.form(chat, &item, window, cx);
                rows::item(place, &item, open, form, &self.chats.clone(), cx)
            });
            let mut parts: Vec<AnyElement> = [line, item, below].into_iter().flatten().collect();
            return match parts.len() {
                0 | 1 => parts.pop(),
                _ => Some(div().v_flex().children(parts).into_any_element()),
            };
        }

        let connected = *chats.link() == Link::Connected;
        let has_started = !chats.chat(chat)?.starts_with_message();
        let is_under_way = chats.chat(chat)?.progress.is_some();
        let mut waiting = transcript.waiting().iter();
        let waiting = waiting
            .by_ref()
            .filter(|prompt| prompt.delivery != Delivery::Withdrawn)
            .nth(index - items.len())
            .filter(|prompt| only.is_none_or(|only| only == prompt.id))
            .cloned();
        waiting.map(|waiting| {
            let of = RowOf::Waiting(waiting.id);
            let place = Place { chat, index, of };
            rows::waiting(place, &waiting, has_started, connected, is_under_way, cx)
        })
    }

    fn steps_at(&self, place: Place, transcript: &Transcript) -> Steps {
        let index = place.index;
        let items = transcript.items();
        if !steps::is_finished(items, index) {
            return Steps::Apart;
        }

        let follows_another = steps::follows_finished(items, index);
        if follows_another && self.shown_steps.is_empty() {
            return Steps::Hidden;
        }

        let Some(around) = steps::around(items, index) else {
            return Steps::Apart;
        };

        let origins = transcript.origins();
        let start = Place {
            index: around.start,
            of: RowOf::Entry(origins[around.start]),
            ..place
        };
        let mut steps = origins[around.clone()].iter();
        let is_shown = steps.any(|origin| {
            let step = (place.chat, RowOf::Entry(*origin));
            self.shown_steps.contains(&step)
        });
        if follows_another {
            return if is_shown {
                Steps::Apart
            } else {
                Steps::Hidden
            };
        }

        let finished: Vec<&Item> = around
            .filter(|index| steps::is_finished(items, *index))
            .map(|index| &items[index])
            .collect();
        if finished.len() == 1 {
            return Steps::Apart;
        }

        Steps::First(start, steps::summary(finished.into_iter()), is_shown)
    }

    /// The fields of an open question, as filled in so far.
    fn form(
        &mut self,
        chat: ChatId,
        item: &Item,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Form>> {
        let Item::Question(question) = item else {
            return None;
        };
        let Ask::Form(schema) = &question.ask else {
            return None;
        };
        if question.answer != Answer::Open {
            return None;
        }

        let key = (chat, question.request);
        if let Some(form) = self.forms.get(&key) {
            return Some(form.clone());
        }

        let form = Form::new(schema, window, cx)?;
        let form = cx.new(|_| form);
        self.forms.insert(key, form.clone());
        Some(form)
    }

    fn show_refusal(&mut self, refused: Refused, window: &mut Window, cx: &mut Context<Self>) {
        let title = match &refused.action {
            Action::Open(_) => "The chat could not be opened",
            Action::Stop(..) => "The agent was not stopped",
            Action::Retry(..) => "The message was not sent again",
            Action::CloneAgain(..) => "The repository was not cloned",
            Action::Withdraw(..) => "The message was not taken back",
            Action::Answer(..) => "The answer was not sent",
            Action::ChangeRoute(..) => "The route was not changed",
            Action::ChangePlace(chat, wanted) => {
                let chat = self.chats.read(cx).chat(*chat);
                let shown = chat.map(|chat| &chat.next_place().machine);
                if shown.is_some_and(|shown| *shown != wanted.machine) {
                    "The machine was not changed"
                } else {
                    "The sandbox was not changed"
                }
            }
            Action::ChangeLimits(..) => "The limits were not changed",
            Action::SetArchived(_, true) => "The chat was not archived",
            Action::SetArchived(_, false) => "The chat was not restored",
            Action::Delete(_) => "The chat was not deleted",
        };
        let view = cx.entity();
        let action = refused.action;
        let notification = failure_notice(title, refused.message).action(move |_, _, cx| {
            let view = view.clone();
            let action = action.clone();
            quiet_button("try-again", "Try again", cx).on_click(cx.listener(
                move |notification, _, window, cx| {
                    view.update(cx, |view, cx| view.act(action.clone(), window, cx));
                    notification.dismiss(window, cx);
                },
            ))
        });
        window.push_notification(notification, cx);
    }

    pub fn confirm_delete(&mut self, chat: ChatId, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.title(chat, cx);
        let chats = self.chats.clone();
        let view = cx.entity();
        confirm_or(
            format!("Delete “{title}”?"),
            "It is deleted from all your machines. This cannot be undone.",
            "Delete",
            window,
            cx,
            move |is_confirmed, window, cx| {
                if is_confirmed {
                    chats.update(cx, |chats, cx| chats.act(Action::Delete(chat), cx));
                }

                view.update(cx, |this, cx| this.write(window, cx));
            },
        );
    }

    pub fn title(&self, chat: ChatId, cx: &App) -> SharedString {
        let summary = self.chats.read(cx).summary(chat);
        summary.map_or_else(|| "Untitled chat".into(), chat_title)
    }

    /// The route the open chat last ran on, and the model. `None` while it has no
    /// route to go on with.
    pub fn runs_on(&self, cx: &App) -> Option<(String, Option<String>)> {
        let chats = self.chats.read(cx);
        let id = chats.current()?;
        let chat = chats.chat(id)?;
        let transcript = &chat.transcript;
        let (next, _) = self.route_of(id, cx)?;
        let network = self.network(cx)?;
        let group = chats.summary(id)?.group;
        let route = match transcript.last_route() {
            Some(ran_on) => ran_on.route.or_else(|| network.default_route(group))?,
            None => next,
        };
        let route = network.route(route)?;
        let model = transcript.agent().and_then(|agent| {
            let model = agent.model.as_ref()?;
            Some(chats.model_name(&agent.harness, agent.account, model))
        });
        Some((route.name.clone(), model))
    }

    fn messages(&self, chat: ChatId, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let window = cx.entity();
        let drawn = self.drawn.clone();
        let list =
            MessageScroller::new("messages", self.scroller.clone(), move |index, view, cx| {
                let row = window.update(cx, |this, cx| this.framed_row(chat, index, view, cx));
                let drawn = drawn.clone();
                let edge = canvas(
                    move |bounds, _, _| {
                        drawn.borrow_mut().edges.insert(index, bounds.bottom());
                    },
                    |_, _, _, _| {},
                );
                row.relative().child(edge.absolute().size_full())
            })
            .with_row_style(StyleRefinement::default().pb_0())
            .with_bottom_fade(cx.theme().background);
        let window = cx.entity();
        let (scroller, drawn) = (self.scroller.clone(), self.drawn.clone());
        let holds = canvas(
            move |bounds, view, cx| {
                window.update(cx, |this, cx| this.hold_row(chat, bounds, view, cx));
            },
            move |_, _, _, cx| drawn.borrow_mut().at = scroller.read(cx).logical_scroll_top(),
        );
        let loads_slowly = self
            .chats
            .read(cx)
            .chat(chat)
            .is_some_and(Chat::loads_slowly);
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(holds.absolute().size_full())
            .child(list)
            .when(loads_slowly, |this| {
                let loading = div()
                    .id("loading-earlier")
                    .test_support()
                    .role(Role::Status)
                    .aria_label("Loading earlier messages")
                    .child(Spinner::new().small());
                let top = div().absolute().top_2().left_0().right_0().h_flex();
                this.child(top.justify_center().child(loading))
            })
    }

    /// What the agent is doing, said aloud by a screen reader when it changes.
    fn progress(&self, cx: &App) -> AnyElement {
        let chats = self.chats.read(cx);
        let chat = chats.current().and_then(|chat| chats.chat(chat));
        let is_shown = *chats.link() == Link::Connected && !self.held;
        let under_way =
            chat.filter(|chat| is_shown && !chat.stopping() && chat.status != Status::Waiting);
        if let Some(progress) = under_way.and_then(|chat| chat.progress.as_ref()) {
            return under_way_line(progress, cx).into_any_element();
        }

        let clones_again = chat.is_some_and(Chat::clones_again);
        let text = match chat.map(|chat| (chat.status, chat.stopping())) {
            _ if *chats.link() == Link::Connecting => "Connecting to Mycelium Runtime",
            _ if self.held && self.attached.read(cx).is_preparing() => "Getting the images ready",
            _ if self.held => match self.has_route(cx) {
                HasRoute::NotChosen => "Choose a route to send this message",
                _ => "Waiting for the list of routes",
            },
            _ if *chats.link() != Link::Connected => "",
            Some((_, true)) => "Stopping",
            _ if clones_again => "Starting",
            Some((Status::Starting, _)) => "Starting",
            Some((Status::Working, _)) => "Working",
            Some((Status::Waiting, _)) => "Waiting for your answer",
            _ => "",
        };
        let is_for_person = text.starts_with("Choose") || text == "Waiting for your answer";
        let busy = !text.is_empty() && !is_for_person;
        div()
            .id("progress-line")
            .test_support()
            .aria_label(text)
            .h_flex()
            .gap_2()
            .h(px(24.))
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .when(busy, |this| this.child(Spinner::new().small()))
            .child(LiveRegion::new("progress", text))
            .into_any_element()
    }

    fn message_box(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let chats = self.chats.read(cx);
        let current = chats.current();
        let chat = current.and_then(|chat| chats.chat(chat));
        let status = chat.map(|chat| chat.status);
        let stopping = chat.is_some_and(Chat::stopping);
        let stoppable = current.zip(chat.and_then(Chat::to_stop));
        let working =
            matches!(status, Some(Status::Working | Status::Waiting)) || stoppable.is_some();
        let has_images = !self.attached.read(cx).is_empty();
        let empty = self.input.read(cx).value().trim().is_empty() && !has_images;
        let problem = self.image_problem(cx).map(|problem| {
            div()
                .id("image-problem")
                .test_support()
                .role(Role::Alert)
                .aria_label(SharedString::from(problem.clone()))
                .h_flex()
                .gap_2()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(Icon::new(IconName::CircleAlert).small())
                .child(div().min_w_0().child(problem))
        });
        let view = cx.entity();
        let chip = view.clone();
        let is_touch = touch::is_on(cx);
        let (mut choices, others) = match current {
            Some(chat) => (Vec::new(), self.chat_choices(chat, cx)),
            None => {
                let host = self.host.clone();
                let places = host.choices(self.group(cx), window, cx);
                (places, self.new_chat_choices(cx))
            }
        };
        let is_typing = self.input.focus_handle(cx).is_focused(window);
        let has_places = !choices.is_empty();
        if current.is_none() {
            choices.extend(self.group_choice(cx));
        }

        let places = (is_touch && has_places).then(|| {
            let places = choices.drain(..);
            div()
                .h_flex()
                .flex_wrap()
                .gap_y_1()
                .ml(px(-8.))
                .children(places.map(|place| div().min_w_0().max_w_full().child(place)))
        });
        choices.extend(others);
        let button = if is_touch { touch::PRESSED } else { px(34.) };
        let round = if is_touch { px(24.) } else { px(9.) };
        let attach = Button::new("attach")
            .ghost()
            .when(is_touch, |this| this.with_size(touch::KIT_SIZE))
            .size(button)
            .rounded(round)
            .icon(rows::icon(rows::ATTACH))
            .accessibility_label("Attach images")
            .tooltip("Attach images")
            .on_click(cx.listener(|this, _, window, cx| {
                this.choose_images(window, cx);
            }));
        let colours = *palette(cx);
        let send = match self.has_route(cx) {
            HasRoute::NoneToChoose => filled_button(
                "send",
                colours.hover,
                colours.dialog_button_hover,
                colours.text,
                cx,
            ),
            _ => Button::new("send").primary(),
        };
        let (first, last) = match is_touch {
            true => (Some(attach), None),
            false => (None, Some(attach)),
        };
        let content = div()
            .v_flex()
            .gap_3()
            .pt(px(12.))
            .pr(px(9.))
            .pb(px(9.))
            .pl(px(15.))
            .rounded(px(14.))
            .when(is_touch, |this| {
                this.gap_1()
                    .pt(px(12.))
                    .pr_1()
                    .pb_1()
                    .pl_4()
                    .rounded(px(24.))
            })
            .bg(palette(cx).raised)
            .when(has_images, |this| this.child(self.attached.clone()))
            .children(problem)
            .child(
                Textarea::new(&self.input)
                    .on_paste(move |clipboard, window, cx| {
                        view.update(cx, |this, cx| this.paste(clipboard, window, cx))
                    })
                    .token(move |context, _, cx| {
                        let label = context.token().label().clone();
                        let id = context.token().id().clone();
                        let (height, width) = (context.line_height(), context.available_width());
                        let background = match context.is_selected() {
                            true => cx.theme().selection,
                            false => palette(cx).chip,
                        };
                        let remove = format!("Remove {label}");
                        let view = chip.clone();
                        let button = Button::new(ElementId::Name(format!("remove-{label}").into()))
                            .ghost()
                            .border_0()
                            .size(px(24.))
                            .rounded(px(6.))
                            .icon(rows::icon(rows::CLOSE).size(px(14.)))
                            .accessibility_label(remove.clone())
                            .tooltip(remove)
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                let id = id.clone();
                                view.update(cx, |this, cx| {
                                    let range =
                                        this.input.read(cx).tokens().iter().find_map(|span| {
                                            (span.token().id() == &id).then(|| span.range())
                                        });
                                    if let Some(range) = range {
                                        this.input.update(cx, |input, cx| {
                                            input.set_selected_range(range, cx);
                                        });
                                        this.input
                                            .update(cx, |input, cx| input.replace("", window, cx));
                                    }

                                    this.write(window, cx);
                                    cx.notify();
                                });
                            });
                        div()
                            .h_flex()
                            .items_center()
                            .gap(px(7.))
                            .pl(px(8.))
                            .h(height)
                            .max_w(width)
                            .rounded(px(6.))
                            .bg(background)
                            .child(rows::icon(rows::BRANCH).size(px(16.)).flex_none())
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .child(button)
                    })
                    .appearance(false)
                    .mx(-Size::Medium.input_px())
                    .my(-Size::Medium.input_py())
                    .accessibility_id("message")
                    .aria_label("Message"),
            )
            .children(places)
            .child(
                div()
                    .h_flex()
                    .items_end()
                    .gap(px(6.))
                    .ml(px(-8.))
                    .when(is_touch, |this| this.gap_1().ml(px(-12.)))
                    .children(first)
                    .child(
                        div()
                            .h_flex()
                            .flex_1()
                            .min_w_0()
                            .flex_wrap()
                            .gap_x(px(6.))
                            .gap_y(px(4.))
                            .children(
                                choices
                                    .into_iter()
                                    .map(|choice| div().min_w_0().max_w_full().child(choice)),
                            ),
                    )
                    .children(last)
                    .when_some(stoppable.filter(|_| working), |this, (chat, turn)| {
                        this.child(
                            Button::new("stop")
                                .border_0()
                                .size(button)
                                .rounded(round)
                                .when(is_touch, |this| this.bg(cx.theme().foreground))
                                .child(div().size(px(12.)).rounded(px(2.)).bg(if is_touch {
                                    cx.theme().background
                                } else {
                                    cx.theme().foreground
                                }))
                                .accessibility_label("Stop")
                                .tooltip("Stop")
                                .loading(stopping)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.act(Action::Stop(chat, turn), window, cx);
                                })),
                        )
                    })
                    .when(!(working && empty), |this| {
                        this.child(
                            send.size(button)
                                .rounded(round)
                                .icon(IconName::ArrowUp)
                                .accessibility_label("Send")
                                .tooltip("Send")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.send(window, cx);
                                })),
                        )
                    }),
            );
        if is_touch {
            content
        } else {
            typing_edge(content, is_typing, false, cx)
        }
    }

    /// What the person can choose for a new chat besides its place and group.
    fn new_chat_choices(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(network) = self.network(cx) else {
            return Vec::new();
        };

        let (group, chosen) = (self.group(cx), self.route(cx));
        let has_routes = !network.routes_of(group).is_empty();
        if has_routes {
            self.run_choices(None, group, chosen, cx)
        } else {
            Vec::new()
        }
    }

    fn group_choice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let has_groups = self.network(cx)?.groups().len() > 1;
        has_groups.then(|| self.group_menu(cx))
    }

    fn group_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self.group(cx);
        let network = self.network(cx);
        let groups: Vec<(Option<GroupId>, Group)> =
            network.map_or_else(Vec::new, |network| network.groups().to_vec());
        let shown = network.and_then(|network| network.group(chosen));
        let name = shown.map_or_else(String::new, |group| group.name.clone());
        let shown_tile = shown.map(|group| tile(chosen, group, cx));
        if touch::is_on(cx) {
            let symbol = shown.map(|group| symbol(chosen, group, cx));
            let view = cx.entity();
            return pill("group", "Group", symbol, name.into())
                .on_click(move |_, window, cx| {
                    let view = view.clone();
                    let sheet = move |cx: &App| view.read(cx).group_sheet(&view, cx);
                    touch::open_sheet(sheet, window, cx);
                })
                .into_any_element();
        }

        let window = cx.entity();
        Button::new("group")
            .ghost()
            .child(
                div()
                    .h_flex()
                    .min_w_0()
                    .gap_2()
                    .children(shown_tile)
                    .child(div().truncate().child(name.clone())),
            )
            .accessibility_label(format!("Group: {name}"))
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let menu = menu.scrollable(true);
                groups.iter().fold(menu, |menu, (id, group)| {
                    let (window, id) = (window.clone(), *id);
                    let label = group.name.clone();
                    let group = group.clone();
                    let item = PopupMenuItem::element(move |_, cx| {
                        div()
                            .h_flex()
                            .gap_2()
                            .child(tile(id, &group, cx))
                            .child(group.name.clone())
                    });
                    let item = item.accessibility_label(label).checked(id == chosen);
                    menu.item(item.on_click(move |_, _, cx| {
                        window.update(cx, |this, cx| this.choose_group(id, cx));
                    }))
                })
            })
            .into_any_element()
    }

    fn group_sheet(&self, view: &Entity<Self>, cx: &App) -> Sheet {
        let chosen = self.group(cx);
        let groups = self.network(cx).map(Network::groups).unwrap_or_default();
        let entries = groups.iter().map(|(id, group)| {
            let (view, id) = (view.clone(), *id);
            Entry::new(group.name.clone(), move |_, cx| {
                view.update(cx, |this, cx| this.choose_group(id, cx));
            })
            .icon(symbol(id, group, cx))
            .chosen(id == chosen)
        });
        Sheet::new("Group").heading("Group").entries(entries)
    }

    fn choose_group(&mut self, group: Option<GroupId>, cx: &mut Context<Self>) {
        self.group = group;
        self.route = None;
        self.follow_group();
        self.held = false;
        self.follow_place(cx);
        cx.notify();
    }

    /// How the next turn of a chat runs. Empty if there are no routes for it, or
    /// Runtime has not said how it runs.
    fn chat_choices(&self, id: ChatId, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let chats = self.chats.read(cx);
        let Some((summary, chat)) = chats.summary(id).zip(chats.chat(id)) else {
            return Vec::new();
        };

        let group = summary.group;
        let network = self.network(cx);
        let has_routes = network.is_some_and(|network| !network.routes_of(group).is_empty());
        if chat.next_route().is_none() || !has_routes {
            return Vec::new();
        }

        let chosen = self.route_of(id, cx);
        self.run_choices(Some(id), group, chosen, cx)
    }

    /// What a chat runs on besides its route, or new ones.
    fn setup(&self, chat: Option<ChatId>, group: Option<GroupId>, cx: &App) -> Option<Setup> {
        let chats = self.chats.read(cx);
        let network = self.network(cx)?;
        let new = match chat {
            Some(_) => None,
            None => self.host.place(group, cx),
        };
        let is_machine_named = new.as_ref().is_some_and(|new| new.machine.is_some());
        let (place, limits, folder) = match chat {
            Some(id) => {
                let chat = chats.chat(id)?;
                let folder = chats.summary(id)?.folder.clone();
                (chat.next_place(), chat.next_limits(), Some(folder))
            }
            None => (&self.new_place, &self.new_limits, new.map(|new| new.folder)),
        };
        let machines = (!is_machine_named).then(|| {
            let machines = chats.machines().iter();
            let mut machines: Vec<_> = machines
                .filter(|known| network.may_run_on(group, &known.machine))
                .map(|known| (chats.machine_symbol(&known.machine, cx), known.clone()))
                .collect();
            machines.sort_by_key(|(_, machine)| machine.name.to_lowercase());
            machines
        });
        let machine = place.machine.as_ref().map(|machine| {
            let name = chats.machine_name(machine);
            let name = name.map_or_else(|| machine.to_string(), ToOwned::to_owned);
            (chats.machine_symbol(machine, cx), name)
        });
        Some(Setup {
            chat,
            machine,
            machines,
            group: network.group(group)?.name.clone(),
            sandbox: folder.and_then(|folder| network.sandbox(group, &folder, place, limits)),
            place: place.clone(),
        })
    }

    /// The route menu of a chat or of new ones, and a control for each thing beside
    /// the route that was changed.
    fn run_choices(
        &self,
        chat: Option<ChatId>,
        group: Option<GroupId>,
        chosen: Option<(RouteId, Option<AgentChoice>)>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let routes = self.route_entries(group, cx);
        let setup = self.setup(chat, group, cx);
        let label = chosen.as_ref().and_then(|(id, only)| {
            let mut routes = routes.iter();
            routes.find(|route| route.id == *id)?.chosen(only.as_ref())
        });
        let label = label.unwrap_or_else(|| "Choose a route".to_owned());
        let anchor = match chat {
            Some(_) => Anchor::BottomLeft,
            None => Anchor::TopLeft,
        };
        let view = cx.entity();
        if touch::is_on(cx) {
            let route = pill(
                "route",
                "Route",
                Some(rows::icon(rows::ROUTE)),
                label.into(),
            );
            let route = route
                .track_focus(&self.route_focus)
                .on_click(move |_, window, cx| {
                    let view = view.clone();
                    let sheet = move |cx: &App| view.read(cx).route_sheet(&view, chat, cx);
                    touch::open_sheet(sheet, window, cx);
                });
            return vec![route.into_any_element()];
        }

        let controls = setup.as_ref().map(|setup| setup.controls(&view, cx));
        let route = Button::new("route")
            .track_focus(&self.route_focus)
            .ghost()
            .icon(rows::icon(rows::ROUTE))
            .label(label.clone())
            .accessibility_label(format!("Route: {label}"))
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(anchor, move |menu, window, cx| {
                let menu = routes.iter().fold(menu, |menu, route| {
                    let only = chosen.as_ref().filter(|(id, _)| *id == route.id);
                    let is_ticked = only.is_some() && menus::opens_beside(window);
                    let check = is_ticked.then(|| IconName::Check.into());
                    let only = only.map(|(_, only)| only.clone());
                    let (route, view) = (route.clone(), view.clone());
                    let name = route.name.clone();
                    let first = route.models.first().map(|first| first.name.clone());
                    menus::with_submenu(
                        menu,
                        check,
                        &name,
                        first.as_deref(),
                        window,
                        cx,
                        move |menu, window, _| {
                            route_items(menu, chat, &route, only.as_ref(), &view, window)
                        },
                    )
                });
                let menu = menu.separator();
                let menu = match &setup {
                    Some(setup) => setup.lines(menu, &view, window, cx),
                    None => menu,
                };
                let view = view.clone();
                menu.item(
                    PopupMenuItem::new("Edit routes")
                        .icon(IconName::Settings)
                        .on_click(move |_, window, cx| {
                            view.update(cx, |this, cx| this.open_settings("routes", window, cx));
                        }),
                )
            })
            .into_any_element();
        [route]
            .into_iter()
            .chain(controls.into_iter().flatten())
            .collect()
    }

    fn route_sheet(&self, view: &Entity<Self>, chat: Option<ChatId>, cx: &App) -> Sheet {
        let summary = chat.and_then(|chat| self.chats.read(cx).summary(chat));
        let (group, chosen) = match chat {
            Some(chat) => (
                summary.and_then(|summary| summary.group),
                self.route_of(chat, cx),
            ),
            None => (self.group(cx), self.route(cx)),
        };
        let routes = self.route_entries(group, cx).into_iter().map(|route| {
            let only = chosen.as_ref().filter(|(id, _)| *id == route.id);
            let is_chosen = only.is_some();
            let only = only.and_then(|(_, only)| only.as_ref());
            let mut models = route.models.iter();
            let used = models.find(|model| only.is_none_or(|only| *only == model.only));
            let used = used.map(|model| model.name.clone());
            let (view, id) = (view.clone(), route.id);
            let entry = Entry::new(route.name, move |window, cx| {
                view.update(cx, |this, cx| {
                    this.choose_route(chat, id, None, window, cx);
                });
            });
            let entry = entry.chosen(is_chosen);
            match used {
                Some(model) => entry.detail(model),
                None => entry,
            }
        });
        let sheet = Sheet::new("Route").heading("Route").entries(routes);
        let phone = touch::machine(cx);
        let network = self.network(cx);
        let may_change = phone.zip(network);
        let may_change = may_change.is_some_and(|(phone, it)| it.may_change_settings(phone));
        match self.setup(chat, group, cx) {
            Some(setup) => setup.choices(sheet, view, may_change),
            None => sheet,
        }
    }

    /// Changes what a chat runs on next, or new ones.
    fn choose_route(
        &mut self,
        chat: Option<ChatId>,
        route: RouteId,
        only: Option<AgentChoice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = chat {
            let new = RouteChanged {
                route: Some(route),
                agent: only,
            };
            self.act(Action::ChangeRoute(chat, new), window, cx);
            return;
        }

        self.route = Some((route, only));
        self.write(window, cx);
        self.sync(window, cx);
    }

    fn route_entries(&self, group: Option<GroupId>, cx: &App) -> Vec<RouteEntry> {
        let chats = self.chats.read(cx);
        let Some(network) = self.network(cx) else {
            return Vec::new();
        };

        let routes = network.routes_of(group).into_iter();
        routes
            .map(|(id, route)| {
                let mut models: Vec<ModelEntry> = Vec::new();
                for choice in network::choices(route) {
                    let only = network::only(choice);
                    if models.iter().any(|known| known.only == only) {
                        continue;
                    }

                    let account = Some(choice.account);
                    models.push(ModelEntry {
                        name: chats.model_name(&choice.harness, account, &choice.model),
                        harness: chats.harness_name(&choice.harness),
                        only,
                    });
                }

                RouteEntry {
                    id,
                    name: route.name.clone(),
                    models,
                }
            })
            .collect()
    }

    /// Where to make routes, while the open chat or a new one has none to choose from.
    fn no_routes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.has_route(cx) != HasRoute::NoneToChoose {
            return None;
        }

        let chats = self.chats.read(cx);
        let group = match chats.current() {
            Some(chat) => chats.summary(chat)?.group,
            None => self.group(cx),
        };
        let others = self.network(cx).filter(|network| network.has_routes());
        let group = others.and_then(|network| network.group(group));
        let text = group.map_or_else(
            || "There are no routes yet".to_owned(),
            |group| format!("{} has no routes yet", group.name),
        );
        let set_up = main_button("set-up-routes", "Set up routes", cx)
            .track_focus(&self.route_focus)
            .icon(IconName::ExternalLink)
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_settings("routes", window, cx);
            }));
        let problem = problem_row("no-routes".into(), text.into(), set_up, cx);
        Some(self.problem_panel(vec![problem], None, cx))
    }

    /// Why the open chat cannot go on, and what to do about it.
    fn chat_problem(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let chats = self.chats.read(cx);
        let id = chats.current()?;
        let chat = chats.chat(id).filter(|chat| chat.needs_agent())?;
        let agent = chat.transcript.agent()?;
        let name = chats.harness_name(&agent.harness);
        let login = login_of(agent);
        let known = chats.login(&login).map(|known| known.state.clone());
        let is_checking = chats.is_checking_harnesses();
        let is_signed_out = chat.transcript.agent_signed_out();
        let retry = chat.transcript.next_queued();
        let retry = retry.map(|(prompt, content)| Action::Retry(id, prompt, content));
        let problem = match known {
            Some(HarnessState::Ready) => div().child(format!("{name} is ready")),
            Some(state) => harness_problem(&name, &state, login, cx),
            None if is_checking => div().child(format!("Checking {name}")),
            None if is_signed_out => signed_out(&name, login, cx),
            None => div().child(format!("Send the message again when {name} is ready")),
        };
        Some(self.problem_panel(vec![problem], retry, cx))
    }

    fn problem_panel(
        &self,
        problems: Vec<Div>,
        retry: Option<Action>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let retry = retry.map(|retry| {
            main_button("send-again", "Send again", cx).on_click(
                cx.listener(move |this, _, window, cx| this.act(retry.clone(), window, cx)),
            )
        });
        div()
            .v_flex()
            .gap_3()
            .p_3()
            .pl(px(18.))
            .rounded(px(14.))
            .bg(palette(cx).raised)
            .children(problems)
            .children(retry.map(|retry| div().flex().child(retry)))
            .into_any_element()
    }

    /// Why the open chat has work and does not do it.
    fn paused(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, text, failed) = {
            let chats = self.chats.read(cx);
            let id = chats.current()?;
            let chat = chats.chat(id).filter(|chat| chat.progress.is_none())?;
            let pinned = chat.next_place().machine.as_ref();
            let pinned = pinned.filter(|_| chat.has_started());
            let mut machines = chats.machines().iter();
            let offline = machines.find(|known| !known.is_online && Some(&known.machine) == pinned);
            if let Some(machine) = offline {
                let text = format!("This chat waits for {}, which is offline", machine.name);
                (id, text, None)
            } else if let Some((repository, detail)) = chat.failed_clone() {
                let name = repository::full_name(repository).to_owned();
                let detail = detail.to_owned();
                (id, String::new(), Some((name, detail)))
            } else if let Some(waits_for) = &chat.waits_for {
                (id, waits_for.clone(), None)
            } else {
                let paused = chat.transcript.paused();
                let paused = paused.filter(|_| chat.status == Status::Paused)?;
                let now = (self.now)();
                let until = paused.until.filter(|until| !has_passed(until.0, &now));
                let text = match until {
                    Some(until) => format!(
                        "{}. Runtime tries again {}",
                        paused.detail.trim_end_matches('.'),
                        rows::when(until, &now, cx)
                    ),
                    None => paused.detail.clone(),
                };
                (id, text, None)
            }
        };
        if let Some((name, detail)) = failed {
            let again = Action::CloneAgain(id);
            let title = format!("{name} could not be cloned");
            let label = format!("{title}. {detail}");
            let panel = div()
                .id("clone-failed")
                .test_support()
                .role(Role::Alert)
                .aria_label(SharedString::from(label))
                .max_w(px(680.))
                .v_flex()
                .gap(px(11.))
                .px(px(14.))
                .py(px(13.))
                .rounded(px(14.))
                .bg(palette(cx).raised)
                .child(
                    div()
                        .h_flex()
                        .gap_2()
                        .text_color(cx.theme().danger)
                        .child(Icon::new(IconName::TriangleAlert).small().flex_none())
                        .child(div().flex_1().min_w_0().font_semibold().child(title)),
                )
                .child(div().min_w_0().child(detail))
                .child(div().flex().justify_end().child(
                    main_button("clone-again", "Try again", cx).on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.act(again.clone(), window, cx);
                        },
                    )),
                ));
            return Some(panel.into_any_element());
        }

        let panel = div()
            .id("paused")
            .test_support()
            .role(Role::Status)
            .aria_label(SharedString::from(text.clone()))
            .h_flex()
            .gap_3()
            .p_3()
            .rounded(px(14.))
            .bg(cx.theme().muted)
            .child(Icon::new(IconName::Pause))
            .child(div().flex_1().min_w_0().child(text));
        Some(panel.into_any_element())
    }

    fn lost(&self, lost: Lost, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let remedy = lost.remedy.map(|remedy| {
            let name = match remedy {
                Remedy::Start => "Start Runtime",
                Remedy::Restart => "Restart Runtime",
            };
            main_button("bring-back-runtime", name, cx).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.chats
                        .update(cx, |chats, cx| chats.bring_back_runtime(remedy, cx));
                    this.write(window, cx);
                },
            ))
        });
        div()
            .id("lost")
            .test_support()
            .role(Role::Alert)
            .aria_label(SharedString::from(lost.reason.clone()))
            .h_flex()
            .flex_wrap()
            .gap_3()
            .p_3()
            .rounded(px(14.))
            .bg(cx.theme().muted)
            .child(Icon::new(IconName::CircleAlert).text_color(cx.theme().danger))
            .child(div().flex_1().min_w_0().child(lost.reason))
            .children(remedy)
    }
}

/// Takes the place of "Working" while a chat does something that can take long.
fn under_way_line(progress: &ChatProgress, cx: &App) -> impl IntoElement + use<> {
    let name = SharedString::from(progress.text.clone());
    let amount = progress.amount.filter(|amount| amount.total > 0);
    let of_amount = amount.map(|amount| amount.done as f32 * 100. / amount.total as f32);
    let percent = of_amount.or(progress.percent.map(f32::from));
    let shown = amount.map(in_one_unit);
    let shown = shown.or(progress.percent.map(|percent| format!("{percent}%")));
    let amount = shown.map(|shown| {
        spoken(
            div().flex_none().child(shown.clone()),
            "progress-amount",
            Role::Label,
            shown,
        )
    });
    div()
        .id("progress-line")
        .test_support()
        .aria_label(name.clone())
        .v_flex()
        .gap_2()
        .w_full()
        .max_w(text(PROGRESS_WIDTH, cx))
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(
            div()
                .h_flex()
                .gap_2()
                .child(Spinner::new().small())
                .child(LiveRegion::new("progress", name.clone()).flex_1().min_w_0())
                .children(amount),
        )
        .child(
            Progress::new("progress-bar")
                .loading(percent.is_none())
                .value(percent.unwrap_or_default())
                .h(px(6.))
                .color(palette(cx).accent)
                .accessibility_label(name),
        )
}

/// "340 of 1,200 MB".
fn in_one_unit(amount: ProgressAmount) -> String {
    let (unit, size) = match amount.total {
        1_000_000.. => ("MB", 1_000_000),
        _ => ("kB", 1_000),
    };
    let done = amount.done.min(amount.total) / size;
    let total = amount.total.div_ceil(size);
    format!("{} of {} {unit}", grouped(done), grouped(total))
}

/// "1,200".
fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }

        grouped.push(digit);
    }

    grouped
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chats = self.chats.read(cx);
        let current = chats.current();
        let lost = match chats.link() {
            Link::Lost(lost) => Some(lost.clone()),
            Link::Connecting | Link::Connected => None,
        };
        let is_touch = touch::is_on(cx);
        let restart = lost.clone().or_else(|| chats.other_server().cloned());
        let restart = restart.filter(|_| !is_touch);
        let paused = lost.is_none().then(|| self.paused(cx)).flatten();
        let chat_problem = lost.is_none().then(|| self.chat_problem(cx)).flatten();
        let no_routes = self.no_routes(cx);
        let widest = appearance(cx).chat_width.widest();
        let (new_chat_routes, current_routes) = match current {
            Some(_) => (None, no_routes),
            None => (no_routes, None),
        };
        let host = self.host.clone();
        let added = current.map(|chat| host.above_message_box(chat, window, cx));
        let takes_messages = current.is_none_or(|chat| host.takes_messages(chat, cx));
        let message_box = takes_messages.then(|| self.message_box(window, cx));
        let dock = div()
            .v_flex()
            .gap_2()
            .w_full()
            .min_w_0()
            .when_some(restart, |this, lost| this.child(self.lost(lost, cx)))
            .children(paused)
            .children(chat_problem)
            .children(current_routes)
            .child(self.progress(cx))
            .children(added.into_iter().flatten())
            .children(message_box);
        if let Some(chat) = current {
            self.list_rows(cx);
            let instead = host.instead_of_messages(chat, window, cx);
            let only_turn = host.only_turn(chat, cx);
            if self.only_turn != only_turn {
                self.only_turn = only_turn;
                self.scroller.update(cx, |scroller, cx| {
                    scroller.remeasure_items(0..scroller.item_count(), cx);
                    scroller.scroll_to_end(cx);
                });
            }

            let transcript = self.chats.read(cx).chat(chat).map(|chat| &chat.transcript);
            let lacking = transcript
                .filter(|transcript| only_turn.is_some_and(|turn| transcript.lacks_turn(turn)));
            if let Some(transcript) = lacking {
                let held = u32::try_from(transcript.entry_count()).unwrap_or(u32::MAX);
                let count = held.max(PART);
                cx.defer_in(window, move |this, _, cx| {
                    this.read_earlier(chat, count, cx)
                });
            }

            let messages = match instead {
                Some(instead) => div().flex_1().min_h_0().child(instead).into_any_element(),
                None => self.messages(chat, cx).into_any_element(),
            };
            let dock = dock.when_some(widest, |this, widest| this.max_w(widest + px(24.)));
            return div()
                .v_flex()
                .size_full()
                .child(messages)
                .child(
                    div()
                        .h_flex()
                        .justify_center()
                        .px_3()
                        .pb(if is_touch { px(4.) } else { px(16.) })
                        .child(dock),
                )
                .into_any_element();
        }

        if is_touch {
            return div()
                .v_flex()
                .size_full()
                .justify_end()
                .gap_2()
                .px_3()
                .pb_1()
                .children(new_chat_routes)
                .child(dock)
                .into_any_element();
        }

        let title = self.host.new_title();
        let above = window.viewport_size().height * 0.18;
        let page = div()
            .v_flex()
            .gap_5()
            .w_full()
            .max_w(NEW_CHAT_WIDTH)
            .mx_auto()
            .px_3()
            .pt(above)
            .pb_4()
            .child(
                div()
                    .id("title")
                    .test_support()
                    .role(Role::Heading)
                    .aria_level(1)
                    .aria_label(title.clone())
                    .text_size(text(px(26.), cx))
                    .font_semibold()
                    .child(title),
            )
            .child(dock)
            .children(new_chat_routes);
        div()
            .id("new-chat-page")
            .size_full()
            .overflow_y_scroll()
            .child(page)
            .into_any_element()
    }
}

pub fn tile(id: Option<GroupId>, group: &Group, cx: &App) -> AnyElement {
    let size = px(20.);
    match id {
        Some(_) => group_tile(&group.icon, &group.colour, size, cx).into_any_element(),
        None => no_group_tile(size, cx).into_any_element(),
    }
}

/// Changes how the desktop apps look.
pub fn show_appearance(window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| AppearanceDialog);
    let dialog = FormDialog::new("Appearance")
        .width(px(800.))
        .that_closes_easily();
    dialog.open(view, |_, _| (), window, cx);
}

struct AppearanceDialog;

impl Render for AppearanceDialog {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        AppearanceForm::in_dialog()
    }
}

/// As [`chat_items`], for a phone.
pub fn chat_sheet(chat: ChatId, view: &Entity<ChatView>, cx: &App) -> Sheet {
    let it = view.read(cx);
    let chats = it.chats.read(cx);
    let archived = chats.summary(chat).and_then(|chat| chats.archived(chat));
    let archive = archived.map(|archived| {
        let (name, picture) = archive_or_restore(archived);
        let view = view.clone();
        Entry::new(name, move |window, cx| {
            let action = Action::SetArchived(chat, !archived);
            view.update(cx, |this, cx| this.act(action, window, cx));
        })
        .icon(rows::icon(picture))
    });
    let title = it.title(chat, cx);
    let view = view.clone();
    let delete = Entry::new("Delete", move |window, cx| {
        view.update(cx, |this, cx| this.confirm_delete(chat, window, cx));
    });
    Sheet::new(title)
        .entries(archive)
        .entry(delete.icon(rows::icon(rows::DELETE)))
}

fn archive_or_restore(archived: bool) -> (&'static str, &'static [u8]) {
    if archived {
        ("Restore", rows::RESTORE)
    } else {
        ("Archive", rows::ARCHIVE)
    }
}

/// What can be done with a chat. `archived` is `None` if Runtime does not have it.
pub fn chat_items(
    menu: PopupMenu,
    chat: ChatId,
    archived: Option<bool>,
    view: &Entity<ChatView>,
) -> PopupMenu {
    let archive = archived.map(|archived| {
        let (name, picture) = archive_or_restore(archived);
        let view = view.clone();
        PopupMenuItem::new(name)
            .icon(rows::icon(picture))
            .on_click(move |_, window, cx| {
                let action = Action::SetArchived(chat, !archived);
                view.update(cx, |this, cx| this.act(action, window, cx));
            })
    });
    let view = view.clone();
    let delete = PopupMenuItem::new("Delete")
        .danger()
        .icon(rows::icon(rows::DELETE))
        .on_click(move |_, window, cx| {
            view.update(cx, |this, cx| this.confirm_delete(chat, window, cx));
        });
    archive.into_iter().fold(menu, PopupMenu::item).item(delete)
}

#[derive(Clone)]
struct RouteEntry {
    id: RouteId,
    name: String,
    /// In the order in which they are tried.
    models: Vec<ModelEntry>,
}

#[derive(Clone)]
struct ModelEntry {
    name: String,
    harness: String,
    only: AgentChoice,
}

impl RouteEntry {
    /// Its name and what `only` limits it to. `None` if that is not in it.
    fn chosen(&self, only: Option<&AgentChoice>) -> Option<String> {
        let Some(only) = only else {
            return Some(self.name.clone());
        };

        let mut models = self.models.iter();
        let part = if only.model.is_some() {
            &models.find(|model| model.only == *only)?.name
        } else {
            let model = models.find(|model| model.only.harness == only.harness)?;
            &model.harness
        };
        Some(format!("{}, {part}", self.name))
    }
}

/// What can be chosen of one route, for a chat or for new ones. `chosen` is set
/// if the route is.
fn route_items(
    menu: PopupMenu,
    chat: Option<ChatId>,
    route: &RouteEntry,
    chosen: Option<&Option<AgentChoice>>,
    view: &Entity<ChatView>,
    window: &Window,
) -> PopupMenu {
    let choose = |item: PopupMenuItem, only: Option<AgentChoice>| {
        let (view, id) = (view.clone(), route.id);
        menus::ticked(item, chosen == Some(&only), window).on_click(move |_, window, cx| {
            view.update(cx, |this, cx| {
                this.choose_route(chat, id, only.clone(), window, cx);
            });
        })
    };
    let first = "First available";
    let label = menus::label_in(&route.name, first, window);
    let first = choose(menus::entry(first, label), None);
    route.models.iter().fold(menu.item(first), |menu, model| {
        let item = two_part_item(&route.name, &model.name, &model.harness, false, window);
        menu.item(choose(item, Some(model.only.clone())))
    })
}

/// An entry of the menu `of` with a quieter part at its end, or quiet as a whole.
pub(crate) fn two_part_item(
    of: &str,
    name: &str,
    detail: &str,
    is_quiet: bool,
    window: &Window,
) -> PopupMenuItem {
    let label = menus::label_in(of, &format!("{name}, {detail}"), window);
    let (name, detail) = (name.to_owned(), detail.to_owned());
    PopupMenuItem::element(move |window, cx| {
        let quiet = cx.theme().muted_foreground;
        div()
            .h_flex()
            .w_full()
            .max_w(menus::room_in_entry(window))
            .gap_6()
            .when(is_quiet, |this| this.text_color(quiet))
            .child(div().flex_1().min_w_0().truncate().child(name.clone()))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(quiet)
                    .child(detail.clone()),
            )
    })
    .accessibility_label(label)
}

fn login_of(agent: &AgentStarting) -> Login {
    Login {
        machine: agent.machine.clone(),
        harness: agent.harness.clone(),
        account: agent.account,
        sandboxed: agent.sandboxed,
    }
}

pub fn show_problem(problem: Problem, window: &mut Window, cx: &mut App) {
    let notification = failure_notice(problem.title, problem.message).autohide(false);
    window.push_notification(notification, cx);
}

fn harness_problem(
    name: &str,
    state: &HarnessState,
    login: Login,
    cx: &mut Context<ChatView>,
) -> Div {
    match state {
        HarnessState::Ready => div(),
        HarnessState::NotInstalled { help } => div().child(help.clone()),
        HarnessState::SignedOut { .. } => signed_out(name, login, cx),
    }
}

fn signed_out(name: &str, login: Login, cx: &mut Context<ChatView>) -> Div {
    let id = login.harness.clone();
    let label = "Open Runtime settings";
    let sign_in = main_button(SharedString::from(format!("sign-in-{id}")), label, cx)
        .icon(IconName::ExternalLink)
        .accessibility_label(format!("{label} to sign in to {name}"))
        .on_click(cx.listener(move |this, _, window, cx| this.sign_in(&login, window, cx)));
    let text = format!("{name} is signed out");
    problem_row(format!("signed-out-{id}").into(), text.into(), sign_in, cx)
}

/// What is wrong, and the button that helps. A phone has no settings of Runtime to open.
fn problem_row(id: SharedString, text: SharedString, remedy: Button, cx: &App) -> Div {
    div()
        .h_flex()
        .flex_wrap()
        .justify_between()
        .gap_3()
        .child(
            div()
                .id(ElementId::Name(id))
                .test_support()
                .role(Role::Status)
                .aria_label(text.clone())
                .font_semibold()
                .child(text),
        )
        .when(!touch::is_on(cx), |this| this.child(remedy))
}

/// Shows what is chosen, and opens the sheet to choose another on a phone.
fn pill(id: &'static str, of: &str, icon: Option<Icon>, name: SharedString) -> Button {
    Button::new(id)
        .ghost()
        .h(touch::PRESSED)
        .px(px(5.))
        .rounded(px(24.))
        .accessibility_label(format!("{of}: {name}"))
        .child(
            div()
                .h_flex()
                .min_w_0()
                .gap(px(5.))
                .children(icon.map(|icon| icon.size(px(20.)).flex_none()))
                .child(div().min_w_0().truncate().child(name))
                .child(Icon::new(IconName::ChevronDown).size(px(16.)).flex_none()),
        )
}

pub fn symbol(id: Option<GroupId>, group: &Group, cx: &App) -> Icon {
    match id {
        Some(_) => group_symbol(&group.icon, &group.colour, cx),
        None => no_group_symbol(cx),
    }
}

pub fn chat_title(summary: &ChatSummary) -> SharedString {
    let title = summary.title.as_deref().unwrap_or_default();
    match title.lines().find(|line| !line.trim().is_empty()) {
        Some(line) => line.trim().to_owned().into(),
        None => "Untitled chat".into(),
    }
}
