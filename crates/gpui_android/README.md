# gpui_android

A copy of `pgpui-platform-android` 0.3.0-pled.2 from
<https://github.com/tridtsatx/pgpui>, under Apache-2.0 (`LICENSE-APACHE`), for
Chats on Android.

Changed: it uses `gpui` and `gpui_renderer_wgpu` 0.3.0 instead of the forks of
its author, `platform.rs` reads the fonts of the system itself, and `queue.rs` is
the task queue of `gpui` 0.3.0, which that crate leaves out on Android.
`fonts/` holds Noto Sans (`NotoSans-LICENSE`), because Android has none of the
fonts GPUI falls back to. `ime.rs` compares the field with the keyboard after each
frame, because gpui-base never says that a field changed. `GpuiActivity.kt` gives the
bars of the system dark icons on the light look, and drops events for TalkBack that
come after it was turned off, on which Android throws. `services.rs` opens addresses,
shows Android's picker for images and reads the text size and the setting for
animations. `screen_reader.rs` hands the window to TalkBack with
`accesskit_android` 0.7.5, the last release that takes the `accesskit` of `gpui`
0.3.0.
