//! What several pages draw.

use std::{os::unix::process::CommandExt, process::Stdio, rc::Rc, thread};

use gpui_kit::{
    base::ObservedElement,
    component::{
        ActiveTheme, Sizable, StyledExt, WindowExt,
        button::{Button, ButtonCustomVariant, ButtonVariant, ButtonVariants},
        input::{Input, InputState, Textarea, TextareaState},
        menu::{DropdownMenu, PopupMenuItem},
        notification::Notification,
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use swarm_protocol::{agent::Agent, book::Kept, id::AgentId};
use ui_appearance::{palette, row, spoken, text};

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

/// Something in a list that opens what it names.
pub fn entry(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    is_open: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    div()
        .id(ElementId::Name(id.into()))
        .test_support()
        .role(Role::Link)
        .aria_label(label.into())
        .aria_selected(is_open)
        .focusable()
        .tab_index(0)
        .h_flex()
        .w_full()
        .min_w_0()
        .flex_none()
        .px_2()
        .gap(px(10.))
        .rounded(px(7.))
        .cursor_pointer()
        .text_color(colours.soft)
        .hover(|style| style.bg(colours.hover))
        .focus_visible(|style| style.bg(colours.hover))
        .when(is_open, |this| {
            this.bg(colours.selected).text_color(colours.text)
        })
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
    entry(format!("{place}-{id}"), label, is_open, cx)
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

pub fn icon_button(
    id: impl Into<ElementId>,
    picture: &[u8],
    label: impl Into<SharedString>,
) -> Button {
    let label = label.into();
    Button::new(id)
        .ghost()
        .icon(icon(picture))
        .accessibility_label(label.clone())
        .tooltip(label)
}

/// A button that is not the main one of its place.
pub fn quiet_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    let colours = *palette(cx);
    filled(id, colours.dialog_button, colours.dialog_button_hover, cx)
        .h(row(px(32.), cx))
        .px_3()
        .rounded(px(8.))
        .label(label.into())
}

fn filled(id: impl Into<ElementId>, colour: Hsla, hover: Hsla, cx: &App) -> Button {
    let look = ButtonCustomVariant::new(cx)
        .foreground(palette(cx).text)
        .hover(hover)
        .active(hover);
    Button::new(id).custom(look).bg(colour)
}

/// Shows the chosen value. The caller adds the menu.
pub fn select(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    cx: &App,
) -> Button {
    let colours = *palette(cx);
    let (label, value) = (label.into(), value.into());
    filled(id, colours.raised, colours.hover, cx)
        .h(row(px(36.), cx))
        .w_full()
        .px_3()
        .rounded(px(8.))
        .accessibility_label(format!("{label}: {value}"))
        .child(
            div()
                .h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(div().flex_1().min_w_0().truncate().child(value))
                .child(
                    icon(icons::DOWN)
                        .size(px(14.))
                        .flex_none()
                        .text_color(colours.muted),
                ),
        )
}

/// Opens a menu of the options, with the chosen ones checked.
pub fn pick<T: Clone + 'static>(
    button: Button,
    options: Vec<(SharedString, T, bool)>,
    choose: impl Fn(T, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let choose = Rc::new(choose);
    button.dropdown_menu(move |menu, _, _| {
        options.iter().fold(
            menu.max_w(MENU).scrollable(true),
            |menu, (name, value, is_chosen)| {
                let (choose, value) = (choose.clone(), value.clone());
                menu.item(
                    PopupMenuItem::new(name.clone())
                        .checked(*is_chosen)
                        .on_click(move |_, window, cx| choose(value.clone(), window, cx)),
                )
            },
        )
    })
}

/// A control under its label.
pub fn field(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    div()
        .v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(6.))
        .child(
            div()
                .text_size(text(px(12.5), cx))
                .text_color(palette(cx).muted)
                .child(label.into()),
        )
        .child(control)
}

pub fn text_box(label: impl Into<SharedString>, input: &Entity<InputState>, cx: &App) -> Div {
    div()
        .h_flex()
        .h(row(px(36.), cx))
        .rounded(px(8.))
        .bg(palette(cx).raised)
        .child(Input::new(input).appearance(false).aria_label(label))
}

pub fn long_text_box(
    label: impl Into<SharedString>,
    input: &Entity<TextareaState>,
    height: Pixels,
    cx: &App,
) -> Div {
    div().rounded(px(8.)).bg(palette(cx).raised).child(
        Textarea::new(input)
            .appearance(false)
            .h(height)
            .aria_label(label),
    )
}

/// What went wrong and how to fix it.
pub fn problem(text: impl Into<SharedString>, cx: &App) -> ObservedElement<Stateful<Div>> {
    let text = text.into();
    div()
        .id("problem")
        .test_support()
        .role(Role::Alert)
        .aria_label(text.clone())
        .h_flex()
        .items_start()
        .gap_2()
        .text_color(palette(cx).bad)
        .child(icon(icons::NEEDS_YOU).size_4().flex_none().mt(px(2.)))
        .child(div().min_w_0().child(text))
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

/// Asks before something is done that is hard to undo.
pub fn confirm(
    title: String,
    consequence: String,
    action: &'static str,
    window: &mut Window,
    cx: &mut App,
    act: impl Fn(&mut App) + 'static,
) {
    let act = Rc::new(act);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let act = act.clone();
        dialog
            .centered()
            .title(title.clone())
            .description(consequence.clone())
            .ok_text(action)
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .show_cancel(true)
            .on_ok(move |_, _, cx| {
                act(cx);
                true
            })
    });
}

/// A dialog around a view that draws its own fields and buttons. `submit` runs
/// when Enter is pressed in a field.
pub fn open_dialog(
    title: impl Into<SharedString>,
    width: Pixels,
    view: impl Into<AnyView>,
    submit: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (title, view, submit) = (title.into(), view.into(), Rc::new(submit));
    window.open_dialog(cx, move |dialog, _, cx| {
        let submit = submit.clone();
        dialog
            .title(
                div()
                    .text_size(text(px(17.), cx))
                    .font_semibold()
                    .child(title.clone()),
            )
            .w(width)
            .centered()
            .bg(palette(cx).dialog)
            .text_size(text(px(14.), cx))
            .border_0()
            .close_button(false)
            .overlay_closable(false)
            .on_ok(move |_, window, cx| {
                submit(window, cx);
                false
            })
            .child({
                let content = div().child(view.clone());
                spoken(content, "dialog-content", Role::Group, title.clone())
            })
    });
}

/// The buttons at the foot of a dialog. The main one is behind Cancel.
pub fn dialog_buttons(main: Button, cx: &App) -> Div {
    div()
        .h_flex()
        .justify_end()
        .gap_2()
        .child(
            quiet_button("cancel", "Cancel", cx).on_click(|_, window, cx| window.close_dialog(cx)),
        )
        .child(
            main.primary()
                .h(row(px(32.), cx))
                .px(px(14.))
                .rounded(px(8.)),
        )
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
