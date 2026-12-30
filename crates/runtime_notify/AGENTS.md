# runtime_notify

Owns: showing, replacing and withdrawing notifications through
`org.freedesktop.Notifications`, what a click on one chose, and the variables a
program needs to open a window on the desktop.

Refuses: what to notify about, chats, and starting programs.

Depends on: no crate of this workspace.

## Settled

- zbus runs without its `tokio` feature. Features are shared by the whole
  workspace build, so it would change how the graphical apps run zbus.
- The text of a notification is untrusted.
- A test never uses the real session bus. It starts its own `dbus-daemon`,
  without service directories.
- Nothing connects until there is something to ask the bus.
- Of the environment that systemd holds, only the listed variables are kept: the
  rest can hold secrets.
- Buttons go only on a title and text that are shown exactly as given, without
  the zero width joiner or non-joiner, which stay in the text unseen. A person
  never allows something they could not see whole, so a server that does not show
  the text of a notification gets no buttons either.
- A signal counts only if it comes from the unique name that owned
  `org.freedesktop.Notifications` when the notification was shown, checked here
  and not by match rules: any program on the bus can send to this connection.
- A notification is never replaced in place: the one with the same key is closed
  and a new one is made. A click that is still on its way would otherwise count
  for a text the person never saw.
- The session bus is where `DBUS_SESSION_BUS_ADDRESS` or `XDG_RUNTIME_DIR` says.
  Without both there is none: no default path is tried, so a server with an empty
  environment never reaches a desktop.
