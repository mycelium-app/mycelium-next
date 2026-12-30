//! What several pages draw.

use std::{os::unix::process::CommandExt, process::Stdio, thread};

use gpui_kit::{
    base::ObservedElement,
    component::{
        ActiveTheme, Sizable, StyledExt, WindowExt, notification::Notification, spinner::Spinner,
    },
    *,
};
use swarm_protocol::{agent::Agent, book::Kept, id::AgentId};
use ui_appearance::{list_entry, palette, text};

use crate::{
    icons::{self, icon},
    swarm::Swarm,
    words::{Mark, State},
};

pub const HEADER: Pixels = px(54.);
/// The most a menu takes of the width, so that a long name fits a narrow window.
pub const MENU: Pixels = px(320.);
/// What stands on the colour of a group.
const ON_GROUP: u32 = 0x17181c;

/// The picture of an agent, on the colour of its group.
pub fn agent_picture(agent: AgentId, colour: Hsla, size: Pixels) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        .rounded_full()
        .bg(colour)
        .text_color(rgb(ON_GROUP))
        .child(icons::of_agent(agent).size(size * 0.6))
}

/// The picture of an agent, also of one that was deleted.
pub fn picture_of(agent: AgentId, size: Pixels, swarm: &Swarm, cx: &App) -> Div {
    let book = swarm.book();
    let gone = || book.gone.get(&agent).map(Kept::group);
    let group = book.group_of(agent).or_else(gone).flatten();
    agent_picture(agent, swarm.colour(group, cx), size)
}

/// What stands behind an agent in a list, if it needs a look.
pub fn mark(mark: Mark, cx: &App) -> Option<AnyElement> {
    let colours = *palette(cx);
    match mark {
        Mark::NeedsYou => Some(
            icon(icons::NEEDS_YOU)
                .size(px(15.))
                .text_color(colours.warning)
                .into_any_element(),
        ),
        Mark::Working => Some(Spinner::new().small().into_any_element()),
        Mark::Paused => Some(
            icon(icons::PAUSE)
                .size(px(15.))
                .text_color(colours.muted)
                .into_any_element(),
        ),
        Mark::Still => None,
    }
}

/// An agent in a list, with how it is.
pub fn agent_entry(
    place: &'static str,
    id: AgentId,
    kept: &Kept<Agent>,
    state: &State,
    is_open: bool,
    swarm: &Swarm,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let name = kept.value.name.clone();
    let label = format!("{name}, {}", state.text);
    let colour = swarm.colour(kept.group(), cx);
    list_entry(format!("{place}-{id}"), label, is_open, cx)
        .gap(px(10.))
        .py(px(6.))
        .child(agent_picture(id, colour, px(26.)))
        .child(two_lines(name, state.text.clone(), cx))
        .children(mark(state.mark, cx))
}

/// A name with something quieter under it. Neither goes on in another line.
pub fn two_lines(name: impl Into<SharedString>, detail: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .v_flex()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .truncate()
                .line_height(relative(1.35))
                .font_weight(FontWeight::MEDIUM)
                .child(name.into()),
        )
        .child(
            div()
                .truncate()
                .line_height(relative(1.35))
                .text_size(text(px(12.), cx))
                .text_color(palette(cx).muted)
                .child(detail.into()),
        )
}

pub fn title(
    name: impl Into<SharedString>,
    size: Pixels,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let name = name.into();
    div()
        .id("title")
        .test_support()
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(name.clone())
        .min_w_0()
        .truncate()
        .text_size(text(size, cx))
        .font_semibold()
        .child(name)
}

/// The name of a part of a list.
pub fn heading(name: impl Into<SharedString>, cx: &App) -> ObservedElement<Stateful<Div>> {
    let name = name.into();
    div()
        .id(ElementId::Name(format!("heading-{name}").into()))
        .test_support()
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(name.clone())
        .text_size(text(px(12.5), cx))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette(cx).muted)
        .child(name)
}

/// How much of a limit is used, from 0 to 1.
pub fn bar(
    label: impl Into<SharedString>,
    share: f32,
    height: Pixels,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    div()
        .id("bar")
        .test_support()
        .role(Role::ProgressIndicator)
        .aria_label(label.into())
        .w_full()
        .h(height)
        .rounded_full()
        .overflow_hidden()
        .bg(colours.bar)
        .child(div().h_full().w(relative(share)).bg(colours.accent))
}

/// Starts a program of Mycelium, which goes on when this window closes.
pub fn open_app(
    program: &str,
    arguments: &[&str],
    failure: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    let program = runtime_client::program(program);
    let started = std::process::Command::new(&program)
        .args(arguments)
        .stdin(Stdio::null())
        .process_group(0)
        .spawn();
    match started {
        Ok(mut app) => drop(thread::spawn(move || app.wait())),
        Err(error) => {
            let message = format!("{} could not start: {error}", program.display());
            let notification = Notification::error(message)
                .title(failure)
                .border_0()
                .autohide(false);
            window.push_notification(notification, cx);
        }
    }
}

pub fn code_font(cx: &App) -> SharedString {
    cx.theme().mono_font_family.clone()
}
