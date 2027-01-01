# chats_android

Owns: Chats as an app for Android: its name, its icon and which window it shows.

Refuses: all that it shares with Workspaces, which is `phone_android`'s.

Depends on: `chats_app`, `gpui_android`, `phone_android` and `runtime_protocol`.

- The file in a release is always `mycelium-chats.apk`: `chats_app` opens it by
  that name under `releases/latest/download`.
- `mycelium.chats` and `mycelium.chats.MainActivity` can never change: Android
  takes another name for another app, and a home screen remembers the activity.
