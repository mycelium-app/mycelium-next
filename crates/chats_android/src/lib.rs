//! Chats on Android.

#![cfg(target_os = "android")]

use std::rc::Rc;

use chats_app::window::{self, ChatsWindow};
use gpui_android::AndroidApp;
use jiff::ZonedDateTime;
use phone_android::Program;
use runtime_protocol::release_version;

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    phone_android::run(
        app,
        Program {
            name: "Chats",
            init: window::init,
            window: |chats, window, cx| {
                let now = Rc::new(ZonedDateTime::now);
                ChatsWindow::new(
                    chats,
                    "/nowhere".into(),
                    now,
                    release_version!(),
                    window,
                    cx,
                )
            },
            open: ChatsWindow::open,
        },
    );
}
