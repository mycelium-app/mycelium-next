//! Chats on Android.

#![cfg(target_os = "android")]

mod join;
mod native;
mod place;
mod system;

use std::{rc::Rc, thread};

use chats_app::window::{self, ChatsWindow, TAG};
use gpui_android::AndroidApp;
use gpui_kit::{prelude::*, *};
use jiff::ZonedDateTime;
use runtime_protocol::{
    id::{MachineId, Tag},
    log::Status,
    release_version,
};
use ui_chat::{
    chats::{Chats, ListRead},
    outbox::Outbox,
    touch,
    view::SIZES,
};

use crate::{
    join::{Join, Joined},
    place::Place,
};

enum Shown {
    Join(Entity<Join>),
    Chats(Entity<ChatsWindow>),
}

struct Phone {
    place: &'static Place,
    shown: Shown,
}

impl Phone {
    fn new(
        place: &'static Place,
        outbox: Outbox,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.set_reduce_motion(gpui_android::reduces_motion());
        cx.observe_window_activation(window, |_, _, cx| {
            cx.set_reduce_motion(gpui_android::reduces_motion());
        })
        .detach();
        let shown = if let Some(machine) = place.machine() {
            Shown::Chats(chats(place, machine, outbox, window, cx))
        } else {
            let join = cx.new(|cx| Join::new(place, cx));
            let mut outbox = Some(outbox);
            cx.subscribe_in(&join, window, move |this, _, _: &Joined, window, cx| {
                let Some(machine) = this.place.machine() else {
                    return;
                };

                if let Some(outbox) = outbox.take() {
                    this.shown = Shown::Chats(chats(this.place, machine, outbox, window, cx));
                    cx.notify();
                }
            })
            .detach();
            Shown::Join(join)
        };

        Self { place, shown }
    }
}

impl Render for Phone {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let join = match &self.shown {
            Shown::Join(join) => join.clone(),
            Shown::Chats(chats) => return chats.clone().into_any_element(),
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

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    gpui_android::init(app);
    let Some(place) = place::place() else {
        log::error!("Android has not started the app");
        return;
    };
    let folder = place.folder();
    let (outbox, saving) = match Outbox::open(place.unsent()) {
        Ok(opened) => opened,
        Err(error) => {
            log::error!("unsent messages cannot be kept: {error}");
            return;
        }
    };
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        match runtime {
            Ok(runtime) => runtime.block_on(saving),
            Err(error) => log::error!("unsent messages cannot be kept: {error}"),
        }
    });
    let look = folder.join("appearance.json");

    Application::with_platform(gpui_android::current_platform(false))
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            ui_appearance::init(look, SIZES, cx);
            window::init(cx);
            ui_appearance::scale_text(cx.text_scale_factor(), cx);
            cx.on_text_scale_factor_change(|cx| {
                ui_appearance::scale_text(cx.text_scale_factor(), cx);
            })
            .detach();
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                cx.new(|cx| Phone::new(place, outbox, window, cx))
            })
            .detach_and_log_err(cx);
        });
}

fn chats(
    place: &'static Place,
    machine: &MachineId,
    outbox: Outbox,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ChatsWindow> {
    touch::init(machine.clone(), cx);
    let (connection, updates) = place.open_window();
    let chats = cx.new(|cx| Chats::new(connection, updates, outbox, Tag::new(TAG), cx));
    cx.observe(&chats, move |chats, cx| {
        place.looks_at(chats.read(cx).current())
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
    let now = Rc::new(ZonedDateTime::now);
    let shown = cx.new(|cx| {
        ChatsWindow::new(
            chats,
            "/nowhere".into(),
            now,
            release_version!(),
            window,
            cx,
        )
    });
    if let Some(last) = place.last_open() {
        shown.update(cx, |shown, cx| shown.open(last, window, cx));
    }

    follow_links(place, shown.clone(), window, cx);

    shown
}

/// Opens the chat of each notification that is tapped.
fn follow_links(
    place: &'static Place,
    chats: Entity<ChatsWindow>,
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
                let opened = cx.update(|window, cx| {
                    chats.update(cx, |chats, cx| chats.open(chat, window, cx));
                });
                if opened.is_err() {
                    return;
                }
            }
        })
        .detach();
}
