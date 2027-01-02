# ui_appearance

- **Owns:** how the desktop apps look: the appearance options, the person's saved choice, the theme, the form that shows the options, the dialogs, questions, notices of what did not work, fields, buttons, links and entries of lists that every app uses, with their focus line and busy state, the steps of a sign-in with the browser, the pictures of groups and nodes, the pictures and colours of agents and providers, the words for a point in time, and the short name of a model.
- **Refuses:** anything about Runtime or a chat, except the pictures and colours of agents and providers, and any option that only one app has.
- **May use:** none of our crates.
- `gpui-kit` pins the matching `gpui` and `gpui-component`. Update them only through it, in every app at once.
- The colours come from the boards. Every pair of text and background meets 4.5:1, and `tests/palette.rs` checks it: add new pairs there.
- The choice is kept for the person on this computer, never in the network. A value that cannot be read counts as the default and stays in the file until the person changes that option.
- The fonts are the unchanged files of Inter 4.1 and JetBrains Mono 2.304, under the licences beside them.
