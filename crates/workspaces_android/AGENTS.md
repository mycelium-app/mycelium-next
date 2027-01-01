# workspaces_android

Owns: Workspaces as an app for Android: its name, its icon and which window it
shows.

Refuses: all that it shares with Chats, which is `phone_android`'s.

Depends on: `gpui_android`, `phone_android` and `workspaces_app`.

- The file in a release is always `mycelium-workspaces.apk`.
- `mycelium.workspaces` and `mycelium.workspaces.MainActivity` can never change:
  Android takes another name for another app, and a home screen remembers the
  activity.
