# chats_android

Owns: Chats as an app for Android. Its window, its notifications, the service
that stays connected while it is closed, and the project that packs it.

Refuses: how a chat looks and behaves, which is `ui_chat`'s and `chats_app`'s,
and how a phone takes part in a network, which is `runtime_viewer`'s.

Depends on: `chats_app`, `gpui_android`, `runtime_client`, `runtime_protocol`,
`runtime_viewer`, `ui_appearance` and `ui_chat`.

- `Place` lives as long as the process, and a window as long as its activity.
  Android starts the process without a window after a restart of the phone and
  for an answer from a notification.
- Kotlin holds only what Android wants to have from Kotlin. `system.rs` calls
  `System.kt`, and `Native.kt` calls `native.rs`.
- A notification carries all that its buttons need, because Android may have
  ended the app since it was shown.
- `build.sh release` makes the app for phones. Every release needs the same key,
  because Android updates an app only to one with its key. The key is never in the
  repository.
- The file in a release is always `mycelium-chats.apk`: `chats_app` opens it by
  that name under `releases/latest/download`.
- `mycelium.chats` can never change: Android takes another name for another app.
