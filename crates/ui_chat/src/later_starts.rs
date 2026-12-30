//! What a window of chats does when its app is started again.

use gpui_kit::{Context, Window};
use runtime_client::{arguments, instance::Instance};
use runtime_protocol::id::ChatId;

/// Brings the window to the front for each later start of the app, and opens
/// the chat that the start names.
pub fn follow<T: 'static>(
    app: &'static str,
    mut instance: Instance,
    open: fn(&mut T, ChatId, &mut Window, &mut Context<T>),
    window: &mut Window,
    cx: &mut Context<T>,
) {
    cx.spawn_in(window, async move |this, cx| {
        while let Some(started) = instance.started.recv().await {
            let linked = match arguments::chat(app, &started) {
                Ok(linked) => linked,
                Err(error) => {
                    log::warn!("a second start of the app was not understood: {error}");
                    continue;
                }
            };
            let shown = this.update_in(cx, |this, window, cx| {
                window.activate_window();
                if let Some(chat) = linked {
                    open(this, chat, window, cx);
                }
            });
            if shown.is_err() {
                return;
            }
        }
    })
    .detach();
}
