//! Workspaces on Android.

#![cfg(target_os = "android")]

use std::rc::Rc;

use gpui_android::AndroidApp;
use jiff::ZonedDateTime;
use phone_android::Program;
use workspaces_app::window::{self, WorkspacesWindow};

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    phone_android::run(
        app,
        Program {
            name: "Workspaces",
            init: window::init,
            window: |chats, window, cx| {
                let now = Rc::new(ZonedDateTime::now);
                WorkspacesWindow::new(chats, "/nowhere".into(), now, window, cx)
            },
            open: WorkspacesWindow::open,
        },
    );
}
