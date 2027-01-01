//! The window of an app: the join page, and the app once the phone is in a network.

use std::thread;

use gpui_android::AndroidApp;
use gpui_kit::{prelude::*, *};
use runtime_protocol::{
    id::{ChatId, MachineId},
    log::Status,
};
use ui_chat::{
    chats::{Chats, ListRead},
    outbox::Outbox,
    swipe, touch,
    view::SIZES,
};

use crate::{
    join::{Join, Joined},
    place::{self, Place},
    share::SignedIn,
};

/// What an app shows once the phone is in a network.
pub struct Program<W> {
    pub name: &'static str,
    pub init: fn(&mut App),
    pub window: fn(Entity<Chats>, &mut Window, &mut Context<W>) -> W,
    pub open: fn(&mut W, ChatId, &mut Window, &mut Context<W>),
}

enum Shown<W> {
    Join(Entity<Join>),
    /// With the connection it was opened for.
    App(Entity<W>, u64),
}

struct Phone<W> {
    place: &'static Place,
    program: Program<W>,
    shown: Shown<W>,
}

impl<W: Render> Phone<W> {
    fn new(
        place: &'static Place,
        program: Program<W>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.set_reduce_motion(gpui_android::reduces_motion());
        cx.observe_window_activation(window, |_, _, cx| {
            cx.set_reduce_motion(gpui_android::reduces_motion());
        })
        .detach();
        let mut signed_in = place.signed_in();
        let now = signed_in.borrow_and_update().clone();
        let app = match now {
            SignedIn::Yes { machine, run } if !place.must_ask() => {
                open_app(place, &machine, &program, window, cx).map(|app| Shown::App(app, run))
            }
            _ => None,
        };
        let shown = app.unwrap_or_else(|| Shown::Join(Self::join(place, &program, window, cx)));
        cx.spawn_in(window, async move |this, cx| {
            while signed_in.changed().await.is_ok() {
                let now = signed_in.borrow_and_update().clone();
                let followed = this.update_in(cx, |this, window, cx| {
                    this.follow(&now, window, cx);
                });
                if followed.is_err() {
                    return;
                }
            }
        })
        .detach();

        Self {
            place,
            program,
            shown,
        }
    }

    fn join(
        place: &'static Place,
        program: &Program<W>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Join> {
        let join = cx.new(|cx| Join::new(place, program.name, cx));
        cx.subscribe_in(&join, window, |this, _, _: &Joined, window, cx| {
            this.place.asked();
            let now = this.place.signed_in().borrow().clone();
            if let SignedIn::Yes { machine, run } = now {
                this.open(&machine, run, window, cx);
            }
        })
        .detach();

        join
    }

    fn open(&mut self, machine: &MachineId, run: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(app) = open_app(self.place, machine, &self.program, window, cx) {
            self.shown = Shown::App(app, run);
            cx.notify();
        }
    }

    /// The join page follows it by itself.
    fn follow(&mut self, now: &SignedIn, window: &mut Window, cx: &mut Context<Self>) {
        let Shown::App(_, before) = &self.shown else {
            return;
        };

        match now {
            SignedIn::Yes { run, .. } if run == before => {}
            SignedIn::Yes { machine, run } => self.open(machine, *run, window, cx),
            _ => {
                let join = Self::join(self.place, &self.program, window, cx);
                self.shown = Shown::Join(join);
                cx.notify();
            }
        }
    }
}

impl<W: Render> Render for Phone<W> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let join = match &self.shown {
            Shown::Join(join) => join.clone(),
            Shown::App(app, _) => return app.clone().into_any_element(),
        };
        let edges = window.insets().effective();
        div()
            .size_full()
            .bg(ui_appearance::palette(cx).background)
            .pt(edges.top)
            .pb(edges.bottom)
            .pl(edges.left)
            .pr(edges.right)
            .child(join)
            .into_any_element()
    }
}

/// Runs the app until Android ends it. Call it in `android_main`.
pub fn run<W: Render>(app: AndroidApp, program: Program<W>) {
    gpui_android::init(app);
    let Some(place) = place::place() else {
        log::error!("Android has not started the app");
        return;
    };
    let folder = place.folder();
    let look = folder.join("appearance.json");

    Application::with_platform(gpui_android::current_platform(false))
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            ui_appearance::init(look, SIZES, cx);
            swipe::set_back_picture(gpui_android::shows_back_picture, cx);
            touch::set_saver(
                |path| gpui_android::finish_saving(path).map_err(|error| error.to_string()),
                cx,
            );
            (program.init)(cx);
            ui_appearance::scale_text(cx.text_scale_factor(), cx);
            cx.on_text_scale_factor_change(|cx| {
                ui_appearance::scale_text(cx.text_scale_factor(), cx);
            })
            .detach();
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                cx.new(|cx| Phone::new(place, program, window, cx))
            })
            .detach_and_log_err(cx);
        });
}

fn open_app<W: Render>(
    place: &'static Place,
    machine: &MachineId,
    program: &Program<W>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<W>> {
    let (outbox, saving) = match Outbox::open(place.unsent()) {
        Ok(opened) => opened,
        Err(error) => {
            log::error!("unsent messages cannot be kept: {error}");
            return None;
        }
    };
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        match runtime {
            Ok(runtime) => runtime.block_on(saving),
            Err(error) => log::error!("unsent messages cannot be kept: {error}"),
        }
    });
    touch::init(machine.clone(), cx);
    let (connection, updates) = place.open_window();
    let chats = cx.new(|cx| Chats::new(connection, updates, outbox, place.tag().clone(), cx));
    cx.observe(&chats, move |chats, cx| {
        place.looks_at(chats.read(cx).looked_at())
    })
    .detach();
    cx.subscribe(&chats, move |chats, _: &ListRead, cx| {
        let list = chats.read(cx).list().into_iter().flatten();
        let needs_person =
            |status| matches!(status, Status::Waiting | Status::Paused | Status::Failed);
        let waiting: Vec<_> = list
            .filter(|chat| needs_person(chat.status))
            .map(|chat| chat.chat)
            .collect();
        place.system().withdraw_others(&waiting);
    })
    .detach();
    let shown = cx.new(|cx| (program.window)(chats, window, cx));
    follow_links(place, shown.downgrade(), program.open, window, cx);

    Some(shown)
}

/// Opens the chat of each notification that is tapped.
fn follow_links<W: Render>(
    place: &'static Place,
    shown: WeakEntity<W>,
    open: fn(&mut W, ChatId, &mut Window, &mut Context<W>),
    window: &mut Window,
    cx: &mut App,
) {
    let mut linked = place.linked();
    linked.mark_changed();
    window
        .spawn(cx, async move |cx| {
            while linked.changed().await.is_ok() {
                let Some(chat) = place.take_linked() else {
                    continue;
                };
                let opened = shown.update_in(cx, |shown, window, cx| {
                    open(shown, chat, window, cx);
                });
                if opened.is_err() {
                    return;
                }
            }
        })
        .detach();
}
