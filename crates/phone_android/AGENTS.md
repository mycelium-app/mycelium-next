# phone_android

Owns: what Chats and Workspaces share on Android: the phone's place in its
network, how it joins one, the notifications, the service that stays connected
while the apps are closed, and the project that packs both apps.

Refuses: how a chat or a workspace looks and behaves, which is `ui_chat`'s,
`chats_app`'s and `workspaces_app`'s, and how a phone takes part in a network,
which is `runtime_viewer`'s.

Depends on: `gpui_android`, `runtime_client`, `runtime_protocol`,
`runtime_viewer`, `ui_appearance` and `ui_chat`.

- An app is a `Program` in Rust, and an application and an activity in Kotlin.
  Its native library is always packed as `libphone.so`.
- `Place` lives as long as the process, and a window as long as its activity.
  Android starts the process without a window after a restart of the phone and
  for an answer from a notification.
- Both apps are one machine in the network, and only one of them ever connects.
  `standing.rs` decides which, and `share.rs` does it. An app that cannot be
  asked may still be connected, so the other waits for it. Only one that is not
  installed, is disabled or says that it has no login is replaced.
- The two apps may have different versions. One refuses what it does not know,
  and stays signed in. The login goes to the other only in an answer, after both
  have checked that the same key signed them.
- Kotlin holds only what Android wants to have from Kotlin. `system.rs` calls
  `System.kt`, and `Native.kt` calls `native.rs`.
- A notification carries all that its buttons need, because Android may have
  ended the app since it was shown.
- `build.sh release` makes the apps for phones. Every release needs the same key,
  because Android updates an app only to one with its key. The key is never in the
  repository.
