//! The window: the rail, the list of workspaces, and the page beside them.

use std::{
    collections::{HashMap, HashSet},
    mem,
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use artefacts_client::Target;
use gpui_kit::{
    component::{
        ActiveTheme, StyledExt, TitleBar, WindowExt,
        button::Button,
        input::{InputEvent, InputState},
    },
    prelude::FluentBuilder,
    *,
};
use jiff::ZonedDateTime;
use runtime_protocol::{
    id::{ChatId, GroupId, Timestamp},
    settings::Group,
};
use ui_appearance::{confirm, palette};
use ui_chat::{
    chats::{Action, Chats, Membership},
    network::Network,
    touch,
    view::{ChatView, TEXT, show_appearance},
};
use workspaces_protocol::{
    message::{Change, Request, What},
    record::AssistantId,
};

use crate::{
    artefacts_page::{ArtefactsPage, LeaveArtefacts},
    assistant_form::AssistantForm,
    branches::Branches,
    cards::Cards,
    changes::{Changes, Leave},
    controls::text,
    desk::Desk,
    desktop::Desktop,
    folder_menu::{FolderMenu, OpenGitTool},
    git::Open,
    header::{show_artefacts_failure, show_failure},
    listing::{self, Entry, Stage},
    phone::{Opened, Phone},
    place::Place,
    reach::Reach,
    screen,
    servers::{NotChanged, Servers},
    shelf::{AnotherPerson, NotDone, OpenSettings, Shelf},
    side::{Ask, Side},
    terminal,
    walkthrough::WalkthroughPage,
    widgets::{PAGE_WIDTH, title, title_bar},
};

actions!(workspaces_app, [NewWorkspace, ToggleSidebar]);

const MINUTE: Duration = Duration::from_secs(60);
/// The list and a chat fit beside each other.
const FITS_SIDEBAR: Pixels = px(960.);
/// The list, a chat and the side panel fit beside each other.
const FITS_PANEL: Pixels = px(1200.);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-n", NewWorkspace, None),
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
    ]);
    terminal::init(cx);
    screen::init(cx);
}

/// What the window shows beside the rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// The open workspace, or a new one.
    Workspaces,
    Assistants,
    NewAssistant,
    Artefacts,
    NeedsYou,
    History,
    /// Only on a phone.
    Appearance,
}

impl Page {
    /// Whether the list of workspaces is beside it.
    pub fn has_list(self) -> bool {
        matches!(
            self,
            Self::Workspaces | Self::Assistants | Self::NewAssistant
        )
    }
}

/// What shows in place of the open chat.
pub(crate) enum Main {
    Changes(Entity<Changes>),
    Walkthrough(Entity<WalkthroughPage>),
    Desktop {
        shown: Entity<Desktop>,
        _changes: Subscription,
    },
}

/// A part of the window that a person shows or hides. Where it does not fit beside
/// the page, it is hidden until it is asked for, and then in front.
#[derive(Clone, Copy, Default)]
pub struct Drawer {
    is_hidden: bool,
    is_in_front: bool,
}

impl Drawer {
    pub fn is_shown(self, fits: bool) -> bool {
        if fits {
            !self.is_hidden
        } else {
            self.is_in_front
        }
    }

    pub fn show(&mut self, fits: bool, is_shown: bool) {
        if fits {
            self.is_hidden = !is_shown;
        } else {
            self.is_in_front = is_shown;
        }
    }

    /// The person went on to something that it would cover.
    pub fn step_back(&mut self) {
        self.is_in_front = false;
    }
}

pub struct WorkspacesWindow {
    pub(crate) chats: Entity<Chats>,
    pub(crate) servers: Entity<Servers>,
    pub(crate) view: Entity<ChatView>,
    pub(crate) branches: Entity<Branches>,
    pub(crate) reach: Reach,
    pub(crate) side: Entity<Side>,
    pub(crate) shelf: Entity<Shelf>,
    pub(crate) artefacts: Entity<ArtefactsPage>,
    pub(crate) folder_menu: Entity<FolderMenu>,
    pub(crate) phone: Phone,
    pub(crate) main: Option<Main>,
    pub(crate) cards: Rc<Cards>,
    pub(crate) new_assistant: Option<Entity<AssistantForm>>,
    /// The assistants' chats that a server was asked to start, and whether it still
    /// may do so.
    starting: HashMap<ChatId, bool>,
    /// The chat that each assistant had last.
    assistant_chats: HashMap<AssistantId, ChatId>,
    pub(crate) now: Rc<dyn Fn() -> ZonedDateTime>,
    pub(crate) page: Page,
    pub(crate) sidebar: Drawer,
    pub(crate) panel: Drawer,
    /// Only what is in this group is listed. `Some(None)` is no group.
    pub(crate) only_group: Option<Option<GroupId>>,
    pub(crate) shows_settled: bool,
    /// The workspace to go back to from another page.
    last: Option<ChatId>,
    /// Where the open workspace stood when it was opened. It stays there while the
    /// person reads it.
    opened_at: Option<(ChatId, Stage)>,
    /// What was last said to be seen, so that a refusal does not repeat it.
    seen: HashMap<ChatId, Timestamp>,
    deleting: HashMap<ChatId, Option<GroupId>>,
    /// The answers to flagged chats that are being written.
    pub(crate) replies: HashMap<ChatId, Entity<InputState>>,
    pub(crate) search: Entity<InputState>,
}

impl WorkspacesWindow {
    /// `settings_program` is the app that changes the settings of Runtime. `now` is
    /// the clock and the time zone.
    pub fn new(
        chats: Entity<Chats>,
        settings_program: PathBuf,
        now: Rc<dyn Fn() -> ZonedDateTime>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let servers = cx.new(|cx| Servers::new(chats.clone(), cx));
        let place = cx.new(|cx| Place::new(chats.clone(), servers.clone(), cx));
        let folder_menu =
            cx.new(|cx| FolderMenu::new(place.clone(), chats.clone(), servers.clone(), window, cx));
        let branches = cx.new(|cx| Branches::new(chats.clone(), servers.clone(), cx));
        let shelf = cx.new(|cx| Shelf::new(chats.clone(), servers.clone(), cx));
        let open_todos = cx.new(|_| HashSet::new());
        let cards = Rc::new(Cards::new(servers.clone()));
        let desk = Rc::new(Desk {
            chats: chats.clone(),
            servers: servers.clone(),
            shelf: shelf.clone(),
            place: place.clone(),
            folder_menu: folder_menu.clone(),
            open_todos: open_todos.clone(),
            cards: cards.clone(),
            window: cx.weak_entity(),
        });
        let clock = now.clone();
        let view =
            cx.new(|cx| ChatView::new(chats.clone(), desk, settings_program, clock, window, cx));

        cx.observe_in(&chats, window, |this, _, window, cx| {
            this.follow(window, cx);
        })
        .detach();
        cx.observe_in(&servers, window, |this, _, window, cx| {
            this.view.update(cx, |_, cx| cx.notify());
            this.follow(window, cx);
        })
        .detach();
        cx.observe(&place, |this, _, cx| {
            this.view.update(cx, |view, cx| {
                view.follow_place(cx);
                cx.notify();
            });
        })
        .detach();
        cx.observe(&folder_menu, |this, _, cx| {
            this.view.update(cx, |_, cx| cx.notify());
            cx.notify();
        })
        .detach();
        cx.observe(&open_todos, |this, _, cx| {
            this.view.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.observe(&branches, |_, _, cx| cx.notify()).detach();
        cx.observe(&shelf, |this, _, cx| {
            this.view.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.subscribe_in(&shelf, window, |_, shelf, refused: &NotDone, window, cx| {
            let (shelf, deed, person) = (shelf.clone(), refused.deed.clone(), refused.person);
            let again = move |_: &mut Window, cx: &mut App| {
                let deed = deed.clone();
                shelf.update(cx, |shelf, cx| shelf.try_again(deed, person, cx));
            };
            let message = refused.message.clone();
            show_artefacts_failure(refused.title, message, again, window, cx);
        })
        .detach();
        cx.subscribe_in(&shelf, window, |_, _, _: &AnotherPerson, window, cx| {
            window.remove_notification::<NotDone>(cx);
        })
        .detach();
        cx.subscribe_in(
            &shelf,
            window,
            |this, _, open: &OpenSettings, window, cx| {
                let server = open.0;
                this.view
                    .update(cx, |view, cx| view.open_mcp_server(server, window, cx));
            },
        )
        .detach();
        cx.subscribe_in(
            &folder_menu,
            window,
            |this, _, open: &OpenGitTool, window, cx| {
                let tool = open.0;
                this.view
                    .update(cx, |view, cx| view.open_git_tool(tool, window, cx));
            },
        )
        .detach();
        cx.subscribe_in(
            &servers,
            window,
            |this, _, refused: &NotChanged, window, cx| {
                this.show_refusal(refused.clone(), window, cx);
            },
        )
        .detach();
        cx.observe_window_activation(window, Self::follow).detach();

        let reach = Reach {
            chats: chats.clone(),
            servers: servers.clone(),
            view: view.clone(),
            now: now.clone(),
        };
        let side = cx.new(|cx| Side::new(reach.clone(), shelf.clone(), cx));
        let artefacts = cx.new(|cx| ArtefactsPage::new(reach.clone(), shelf.clone(), window, cx));
        cx.subscribe_in(
            &artefacts,
            window,
            |this, _, _: &LeaveArtefacts, window, cx| {
                this.go_back(window, cx);
            },
        )
        .detach();
        cx.subscribe_in(&side, window, |this, _, ask: &Ask, window, cx| match ask {
            Ask::OpenFile => this.open_on_phone(Opened::File, window, cx),
            Ask::Close => {
                this.panel.show(Self::fits_panel(window), false);
                cx.notify();
            }
            Ask::Open(chat, open) => this.open_changes(*chat, open.clone(), window, cx),
            Ask::OpenArtefact(chat, target) => this.open_artefact(*chat, *target, window, cx),
            Ask::OpenChat(chat) => this.open(*chat, window, cx),
            Ask::ExpandDesktop(desktop) => this.expand_desktop(desktop, window, cx),
        })
        .detach();

        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search workspaces"));
        cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(MINUTE).await;
                let updated = this.update(cx, |this, cx| {
                    this.branches.update(cx, Branches::read_all);
                    this.view.update(cx, |_, cx| cx.notify());
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
        })
        .detach();

        Self {
            chats,
            servers,
            view,
            branches,
            reach,
            side,
            shelf,
            artefacts,
            folder_menu,
            phone: Phone::default(),
            main: None,
            cards,
            new_assistant: None,
            starting: HashMap::new(),
            assistant_chats: HashMap::new(),
            now,
            page: Page::Workspaces,
            sidebar: Drawer::default(),
            panel: Drawer::default(),
            only_group: None,
            shows_settled: false,
            last: None,
            opened_at: None,
            seen: HashMap::new(),
            deleting: HashMap::new(),
            replies: HashMap::new(),
            search,
        }
    }

    /// The chats or the records have changed.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.see_open(window, cx);
        self.forget_deleted(cx);
        self.follow_new_chats(window, cx);
        self.start_awaited(cx);
        self.follow_side(window, cx);
        if self.page == Page::NeedsYou {
            self.watch_questions(cx);
        }

        cx.notify();
    }

    /// The side panel is about the open workspace.
    fn follow_side(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chats = self.chats.read(cx);
        let records = self.servers.read(cx).records();
        let chat = chats.current().filter(|chat| {
            let is_workspace = |summary| !listing::is_assistant(summary);
            records.assistant_of(*chat).is_some() || chats.summary(*chat).is_some_and(is_workspace)
        });
        let assistants = records.assistants().map(|(_, id, known)| known.chat(id));
        let known: Option<HashSet<ChatId>> = chats.list().map(|list| {
            let started = list.map(|summary| summary.chat);
            started.chain(assistants).collect()
        });
        self.side.update(cx, |side, cx| {
            if let Some(known) = known {
                side.keep_only(|chat| known.contains(&chat));
            }

            side.show(chat, window, cx);
        });
    }

    /// An assistant whose chat was deleted gets another one once it is used. What was
    /// written for the old one goes along.
    fn follow_new_chats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let assistants = self.servers.read(cx).records().assistants();
        let now: HashMap<AssistantId, ChatId> = assistants
            .map(|(_, id, known)| (id, known.chat(id)))
            .collect();
        let before = mem::replace(&mut self.assistant_chats, now.clone());
        let replaced = before.into_iter().filter_map(|(id, old)| {
            let new = *now.get(&id)?;
            (new != old).then_some((old, new))
        });
        for (old, new) in replaced {
            if self.last == Some(old) {
                self.last = Some(new);
            }

            self.side
                .update(cx, |side, cx| side.replace(old, new, window, cx));
            self.chats
                .update(cx, |chats, cx| chats.replace(old, new, cx));
        }
    }

    /// Has the servers start the chats of assistants that were opened. Once that
    /// failed, only a message asks for it again.
    fn start_awaited(&mut self, cx: &mut Context<Self>) {
        let awaited: Vec<(ChatId, bool)> = self.chats.read(cx).awaited().collect();
        self.starting
            .retain(|chat, _| awaited.iter().any(|(known, _)| known == chat));
        let servers = self.servers.read(cx);
        let records = servers.records();
        if !servers.is_ready() || !records.is_loaded() {
            return;
        }

        let current = self.chats.read(cx).current();
        let is_gone = |(chat, _): &(ChatId, bool)| {
            Some(*chat) == current && records.assistant_of(*chat).is_none()
        };
        let is_gone = self.page == Page::Workspaces && awaited.iter().any(is_gone);
        let wanted = awaited.into_iter().filter(|(chat, has_unsent)| {
            let is_asked = self.starting.get(chat);
            is_asked.is_none_or(|is_asked| !is_asked && *has_unsent)
        });
        let wanted: Vec<_> = wanted
            .filter_map(|(chat, _)| {
                let assistant = records.assistant_of(chat)?;
                let (group, _) = records.assistant(assistant)?;
                let is_saved = records.is_saved(assistant);
                is_saved.then_some((chat, group, assistant))
            })
            .collect();
        for (chat, group, assistant) in wanted {
            self.starting.insert(chat, true);
            let request = Request::StartAssistant { group, assistant };
            let answer = self
                .servers
                .update(cx, |servers, cx| servers.ask_home(request, cx));
            cx.spawn(async move |this, cx| {
                let Err(message) = answer.await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    this.starting.insert(chat, false);
                    this.chats
                        .update(cx, |chats, cx| chats.refuse_awaited(chat, &message, cx));
                });
            })
            .detach();
        }

        if is_gone {
            self.leave_assistant(cx);
        }
    }

    /// The open assistant is gone.
    pub(crate) fn leave_assistant(&mut self, cx: &mut Context<Self>) {
        self.last = None;
        self.opened_at = None;
        self.show_page(Page::Assistants, cx);
    }

    /// Shows an artefact beside the open chat.
    pub(crate) fn open_artefact(
        &mut self,
        chat: ChatId,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.side.update(cx, |side, cx| {
            side.open_artefact(chat, target, window, cx);
        });
        if touch::is_on(cx) {
            self.open_on_phone(Opened::Artefact, window, cx);
            return;
        }

        self.panel.show(Self::fits_panel(window), true);
        cx.notify();
    }

    fn open_changes(
        &mut self,
        chat: ChatId,
        open: Open,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(git) = self.side.read(cx).git(chat).cloned() else {
            return;
        };

        let commit = match open {
            Open::File => {
                self.open_on_phone(Opened::Diff, window, cx);
                return;
            }
            Open::Changes => None,
            Open::Commit(commit) => Some(commit),
        };
        let page = cx.new(|cx| Changes::new(git, commit, cx));
        cx.subscribe_in(&page, window, move |this, _, leave: &Leave, window, cx| {
            this.leave(chat, leave, window, cx);
        })
        .detach();
        self.main = Some(Main::Changes(page));
        self.panel.step_back();
        if touch::is_on(cx) {
            self.open_on_phone(Opened::Main, window, cx);
        }

        cx.notify();
    }

    /// Shows the desktop in place of the chat. On a phone it is as large as it gets.
    fn expand_desktop(
        &mut self,
        desktop: &Entity<Desktop>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if touch::is_on(cx) {
            return;
        }

        let changes = cx.observe(desktop, |_, _, cx| cx.notify());
        let screen = desktop.read(cx).screen.clone();
        screen.update(cx, |screen, cx| screen.focus(window, cx));
        self.main = Some(Main::Desktop {
            shown: desktop.clone(),
            _changes: changes,
        });
        self.panel.step_back();
        cx.notify();
    }

    /// Has the side panel know whether it is looked at. The frame that shows it is
    /// being drawn, so it hears of it after that.
    fn tell_side(&self, window: &Window, cx: &mut Context<Self>) {
        let is_seen = self.page == Page::Workspaces
            && match &self.main {
                _ if touch::is_on(cx) => self.is_at_parts(),
                None => self.panel.is_shown(Self::fits_panel(window)),
                Some(Main::Desktop { .. }) => true,
                Some(Main::Changes(_) | Main::Walkthrough(_)) => false,
            };
        if self.side.read(cx).is_seen() != is_seen {
            let side = self.side.clone();
            cx.defer(move |cx| side.update(cx, |side, cx| side.set_seen(is_seen, cx)));
        }
    }

    pub(crate) fn leave(
        &mut self,
        chat: ChatId,
        leave: &Leave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_touch = touch::is_on(cx);
        self.main = match leave {
            Leave::ToChat if is_touch => {
                self.go_back(window, cx);
                return;
            }
            Leave::ToChat => None,
            Leave::ToWalkthrough => {
                let reach = self.reach.clone();
                let page = cx.new(|cx| WalkthroughPage::new(reach, chat, window, cx));
                cx.subscribe_in(&page, window, move |this, _, leave: &Leave, window, cx| {
                    this.leave(chat, leave, window, cx);
                })
                .detach();
                Some(Main::Walkthrough(page))
            }
        };
        if is_touch {
            self.open_on_phone(Opened::Main, window, cx);
        }

        cx.notify();
    }

    /// The person has seen what the open workspace did so far.
    fn see_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chats = self.chats.read(cx);
        let open = chats.current().filter(|_| self.page == Page::Workspaces);
        let records = self.servers.read(cx).records();
        let Some(summary) = open.and_then(|chat| chats.summary(chat)) else {
            return;
        };

        if listing::is_assistant(summary) {
            return;
        }

        let entry = listing::entry(summary, chats, records);
        let is_read = window.is_window_active() && records.is_loaded();
        let is_new = self
            .seen
            .get(&entry.chat)
            .is_none_or(|seen| *seen < entry.at);
        if is_read && is_new && entry.stage == Stage::ToReview {
            self.seen.insert(entry.chat, entry.at);
            self.opened_at = Some((entry.chat, entry.stage));
            let what = What::Seen {
                chat: entry.chat,
                at: entry.at,
            };
            self.servers
                .update(cx, |servers, cx| servers.change(entry.group, what, cx));
        }
    }

    /// Removes what was kept about chats that are gone now.
    fn forget_deleted(&mut self, cx: &mut Context<Self>) {
        let chats = self.chats.read(cx);
        if chats.list().is_none() {
            return;
        }

        let gone: Vec<_> = self
            .deleting
            .iter()
            .filter(|(chat, _)| chats.summary(**chat).is_none())
            .map(|(chat, group)| (*chat, *group))
            .collect();
        for (chat, group) in gone {
            self.deleting.remove(&chat);
            self.servers.update(cx, |servers, cx| {
                servers.change(group, What::Forget { chat }, cx);
            });
        }
    }

    pub(crate) fn show_page(&mut self, page: Page, cx: &mut Context<Self>) {
        if touch::is_on(cx) {
            self.show_on_phone(false, self.page, cx);
        }

        self.page = page;
        self.tell_in_front(cx);
        self.sidebar.step_back();
        self.panel.step_back();
        self.main = None;
        match page {
            Page::Workspaces if touch::is_on(cx) => {}
            Page::Workspaces => {
                let records = self.servers.read(cx).records();
                let last = self.last.filter(|chat| {
                    let is_listed = self.chats.read(cx).summary(*chat).is_some();
                    is_listed || records.assistant_of(*chat).is_some()
                });
                match last {
                    Some(chat) => self.open_chat(chat, cx),
                    None => self.chats.update(cx, Chats::write_new),
                }
            }
            Page::NeedsYou => self.watch_questions(cx),
            Page::Artefacts => self.shelf.update(cx, Shelf::read),
            Page::Assistants | Page::NewAssistant | Page::History | Page::Appearance => {}
        }

        cx.notify();
    }

    pub(crate) fn write_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_on_phone(true, self.page, cx);
        self.page = Page::Workspaces;
        self.tell_in_front(cx);
        self.last = None;
        self.opened_at = None;
        self.sidebar.step_back();
        self.panel.step_back();
        self.main = None;
        self.chats.update(cx, Chats::write_new);
        self.view.update(cx, |view, cx| view.write(window, cx));
        cx.notify();
    }

    pub fn open(&mut self, chat: ChatId, window: &mut Window, cx: &mut Context<Self>) {
        self.show_on_phone(true, self.page, cx);
        self.page = Page::Workspaces;
        self.tell_in_front(cx);
        self.last = Some(chat);
        self.opened_at = None;
        self.sidebar.step_back();
        self.panel.step_back();
        self.main = None;
        self.open_chat(chat, cx);
        self.view.update(cx, |view, cx| view.write(window, cx));
        self.see_open(window, cx);
        cx.notify();
    }

    /// Waits until this window can be read, because its page says what is in front.
    pub(crate) fn tell_in_front(&self, cx: &mut Context<Self>) {
        let view = self.view.clone();
        cx.defer(move |cx| view.update(cx, |view, cx| view.tell_in_front(cx)));
    }

    /// The chat of an assistant may still have to be started.
    fn open_chat(&self, chat: ChatId, cx: &mut Context<Self>) {
        let assistant = self.servers.read(cx).records().assistant_of(chat);
        self.chats.update(cx, |chats, cx| match assistant {
            Some(_) => chats.open_awaited(chat, cx),
            None => chats.open(chat, cx),
        });
    }

    pub(crate) fn delete(&mut self, chat: ChatId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.entry(chat, cx) else {
            return;
        };
        let this = cx.entity();
        let consequence = if entry.keeps_folder {
            "The chat is deleted from all your machines. Its folder stays. This cannot be undone."
        } else {
            "The chat and the files in its folder are deleted from all your machines. This cannot be undone."
        };
        confirm(
            format!("Delete “{}”?", entry.name),
            consequence,
            "Delete",
            window,
            cx,
            move |_, cx| {
                this.update(cx, |this, cx| {
                    if touch::is_on(cx) && this.chats.read(cx).current() == Some(chat) {
                        this.show_page(Page::Workspaces, cx);
                    }

                    this.deleting.insert(chat, entry.group);
                    this.chats
                        .update(cx, |chats, cx| chats.act(Action::Delete(chat), cx));
                });
            },
        );
    }

    /// The workspaces, each where the list shows it.
    pub(crate) fn entries(&self, cx: &App) -> Vec<Entry> {
        let chats = self.chats.read(cx);
        let open = chats.current().filter(|_| self.page == Page::Workspaces);
        let mut entries = listing::workspaces(chats, self.servers.read(cx).records());
        entries.retain(|entry| self.is_listed(entry.group));
        for entry in &mut entries {
            if let Some((chat, stage)) = self.opened_at
                && open == Some(chat)
                && entry.chat == chat
                && entry.stage == Stage::Settled
            {
                entry.stage = stage;
            }
        }

        entries
    }

    pub(crate) fn entry(&self, chat: ChatId, cx: &App) -> Option<Entry> {
        let chats = self.chats.read(cx);
        let summary = chats.summary(chat)?;
        let records = self.servers.read(cx).records();
        Some(listing::entry(summary, chats, records))
    }

    pub(crate) fn time(&self) -> Timestamp {
        let now = (self.now)().timestamp().as_millisecond();
        Timestamp(now.try_into().unwrap_or_default())
    }

    pub(crate) fn is_listed(&self, group: Option<GroupId>) -> bool {
        self.only_group.is_none_or(|only| only == group)
    }

    pub(crate) fn network<'a>(&self, cx: &'a App) -> Option<&'a Network> {
        match self.chats.read(cx).network() {
            Membership::In(network) => Some(network),
            Membership::Unknown | Membership::Alone => None,
        }
    }

    pub(crate) fn group<'a>(
        &self,
        id: Option<GroupId>,
        cx: &'a App,
    ) -> Option<(Option<GroupId>, &'a Group)> {
        Some((id, self.network(cx)?.group(id)?))
    }

    pub(crate) fn change(&self, group: Option<GroupId>, what: What, cx: &mut Context<Self>) {
        self.servers
            .update(cx, |servers, cx| servers.change(group, what, cx));
    }

    fn show_refusal(
        &mut self,
        NotChanged { change, message }: NotChanged,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(title) = refusal(&change.what) else {
            return;
        };
        let servers = self.servers.clone();
        let again = move |_: &mut Window, cx: &mut App| {
            let Change { group, what } = change.clone();
            servers.update(cx, |servers, cx| servers.change(group, what, cx));
        };
        show_failure(title, message, again, window, cx);
    }

    pub(crate) fn show_appearance(window: &mut Window, cx: &mut App) {
        show_appearance(window, cx);
    }

    /// The strip at the top of a page, to move the window by.
    pub(crate) fn title_bar(content: impl IntoElement, cx: &App) -> TitleBar {
        title_bar(content, px(24.), palette(cx).background, cx)
    }

    /// The top of a page with its name, and on a phone with the way back.
    pub(crate) fn page_bar(
        name: &'static str,
        after: Option<Button>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if touch::is_on(cx) {
            return Self::page_header(name, after, cx).into_any_element();
        }

        let content = div()
            .h_flex()
            .w_full()
            .max_w(PAGE_WIDTH)
            .mx_auto()
            .child(title(name, px(20.), cx).flex_1())
            .children(after);
        Self::title_bar(content, cx).into_any_element()
    }

    pub(crate) fn fits_panel(window: &Window) -> bool {
        window.viewport_size().width >= FITS_PANEL
    }

    pub(crate) fn fits_sidebar(window: &Window) -> bool {
        window.viewport_size().width >= FITS_SIDEBAR
    }
}

/// `None` for what a person did not ask for, and need not know about.
fn refusal(what: &What) -> Option<&'static str> {
    Some(match what {
        What::Seen { .. } | What::Forget { .. } | What::ForgetArtefactsSignIn { .. } => {
            return None;
        }
        What::Rename { .. } => "The workspace was not renamed",
        What::SetGoal { .. } => "The goal was not saved",
        What::PauseGoal { .. } => "The goal was not paused",
        What::ResumeGoal { .. } => "The goal was not resumed",
        What::RemoveGoal { .. } => "The goal was not removed",
        What::DismissFlag { .. } => "The flag was not removed",
        What::SaveAssistant { .. } => "The assistant was not saved",
        What::SaveInstructions { .. } => "The instructions were not saved",
        What::DeleteAssistant { .. } => "The assistant was not deleted",
        What::SaveSchedule { .. } => "The schedule was not saved",
        What::DeleteSchedule { .. } => "The schedule was not deleted",
        What::SaveSecret { .. } => "The secret was not saved",
        What::RemoveSecret { .. } => "The secret was not removed",
        What::StartWorkflow { .. } => "The workflow was not started",
        What::DeclineWorkflow { .. } => "The workflow was not declined",
        What::ApproveStep { .. } => "The step was not approved",
    })
}

impl Render for WorkspacesWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tell_side(window, cx);
        if touch::is_on(cx) {
            return self.on_phone(window, cx);
        }

        let fits = Self::fits_sidebar(window);
        let shows_sidebar = self.page.has_list() && self.sidebar.is_shown(fits);
        let page = (fits || !shows_sidebar).then(|| {
            let page = match self.page {
                Page::Workspaces => self.workspace(window, cx),
                Page::Assistants => self.all_assistants(cx),
                Page::NewAssistant => self.new_assistant(cx),
                Page::Artefacts => self.artefacts.clone().into_any_element(),
                Page::NeedsYou => self.needs_you(window, cx),
                Page::History => self.history(window, cx),
                Page::Appearance => div().into_any_element(),
            };
            div()
                .id("page")
                .role(Role::Main)
                .v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(page)
        });
        div()
            .flex()
            .size_full()
            .bg(palette(cx).background)
            .text_color(cx.theme().foreground)
            .text_size(text(TEXT, cx))
            .line_height(relative(1.5))
            .on_action(cx.listener(|this, _: &NewWorkspace, window, cx| {
                this.write_new(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                this.toggle_sidebar(window, cx);
            }))
            .child(self.rail(window, cx))
            .when(shows_sidebar, |this| {
                this.child(self.workspace_list(!fits, cx))
            })
            .children(page)
            .into_any_element()
    }
}
