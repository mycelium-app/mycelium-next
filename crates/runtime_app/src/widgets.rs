//! The parts that several pages draw.

use gpui_kit::{
    base::ObservedElement,
    component::{
        Disableable, Icon, Sizable, StyledExt, WindowExt,
        button::{Button, ButtonCustomVariant, ButtonVariant, ButtonVariants},
        clipboard::Clipboard,
        input::{Input, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use runtime_protocol::id::HarnessId;
use ui_appearance::{agent_colours, agent_icon, palette, spoken};

use crate::{
    icons::{self, icon},
    theme,
};

pub const DIALOG_WIDTH: Pixels = px(480.);
/// The least width in which a page has room beside the names of all pages.
const ROOMY: Pixels = px(980.);

/// Whether the window has no room for the names of the pages.
pub fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < ROOMY
}

/// The title of a page, with room for its actions behind it.
pub fn header(title: impl Into<SharedString>, cx: &App) -> Div {
    let title = title.into();
    div()
        .h_flex()
        .flex_none()
        .gap_2()
        .h(px(56.))
        .px(px(20.))
        .child(
            div()
                .id("page-title")
                .test_support()
                .role(Role::Heading)
                .aria_label(title.clone())
                .text_size(theme::page_title(cx))
                .font_weight(FontWeight::SEMIBOLD)
                .min_w_0()
                .truncate()
                .child(title),
        )
        .child(div().flex_1())
}

/// Names the nodes, the first two of more than three.
pub fn listed(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [first, second] => format!("{first} and {second}"),
        [first, second, third] => format!("{first}, {second} and {third}"),
        [first, second, others @ ..] => {
            format!("{first}, {second} and {} others", others.len())
        }
    }
}

/// The title of a part of a page.
pub fn section(title: impl Into<SharedString>, cx: &App) -> ObservedElement<Stateful<Div>> {
    section_title(title, cx).px(px(20.)).pt(px(18.)).pb_2()
}

/// As [`section`], without the space around it.
pub fn section_title(title: impl Into<SharedString>, cx: &App) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let title = title.into();
    div()
        .id(ElementId::Name(title.clone()))
        .test_support()
        .role(Role::Heading)
        .aria_label(title.clone())
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(theme::text_size(cx))
        .text_color(colours.text)
        .child(title)
}

/// The title of one of the lists in a part of a page.
pub fn list_title(title: &'static str, cx: &App) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    section_title(title, cx)
        .flex_none()
        .text_size(theme::small_text(cx))
        .text_color(colours.muted)
}

pub fn row(cx: &App) -> Div {
    let colours = *palette(cx);
    div()
        .h_flex()
        .min_h(ui_appearance::row(px(42.), cx))
        .px(px(20.))
        .gap_4()
        .border_t_1()
        .border_color(colours.line)
}

/// A control under its label.
pub fn field(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    let colours = *palette(cx);
    div()
        .v_flex()
        .gap(px(5.))
        .child(
            div()
                .text_size(theme::small_text(cx))
                .text_color(colours.muted)
                .child(label.into()),
        )
        .child(control)
}

/// The name of one of `count` controls that would have the same one.
pub fn numbered(label: &'static str, at: usize, count: usize) -> SharedString {
    if count == 1 {
        return label.into();
    }

    format!("{label} {}", at + 1).into()
}

/// A field to type in, with what is wrong under it.
pub fn text_field(
    label: &'static str,
    input: &Entity<InputState>,
    error: Option<&SharedString>,
    cx: &App,
) -> Div {
    let control = text_box(label, input, error.is_some(), cx);
    field(label, control, cx).children(error.cloned().map(|error| problem(label, error, cx)))
}

/// A field to type in, for a place that shows what it is in another way.
pub fn text_box(
    label: impl Into<SharedString>,
    input: &Entity<InputState>,
    is_wrong: bool,
    cx: &App,
) -> Div {
    let colours = *palette(cx);
    let line = if is_wrong {
        colours.bad
    } else {
        colours.control
    };
    div()
        .h(ui_appearance::row(px(32.), cx))
        .bg(colours.raised)
        .border_b_1()
        .border_color(line)
        .child(Input::new(input).appearance(false).aria_label(label))
}

/// What went wrong and how to fix it.
pub fn problem(
    id: &'static str,
    text: impl Into<SharedString>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let text = text.into();
    div()
        .id(ElementId::Name(format!("problem-{id}").into()))
        .test_support()
        .role(Role::Alert)
        .aria_label(text.clone())
        .h_flex()
        .items_start()
        .gap_2()
        .text_color(colours.bad)
        .child(icon(icons::WARNING).size_4().flex_none().mt(px(1.)))
        .child(div().min_w_0().child(text))
}

/// Something to know before going on.
pub fn caution(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Note)
        .aria_label(text.clone())
        .h_flex()
        .items_start()
        .gap(px(7.))
        .child(
            icon(icons::WARNING)
                .size_4()
                .flex_none()
                .mt(px(1.))
                .text_color(colours.warning),
        )
        .child(div().min_w_0().child(text))
}

/// A button of this colour.
pub fn filled(id: impl Into<ElementId>, colour: Hsla, hover: Hsla, cx: &App) -> Button {
    let colours = *palette(cx);
    let look = ButtonCustomVariant::new(cx)
        .foreground(colours.text)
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
    select_with_picture(id, label, None, value, cx)
}

/// As [`select`], with the picture of the chosen value before it.
pub fn select_with_picture(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    picture: Option<Icon>,
    value: impl Into<SharedString>,
    cx: &App,
) -> Button {
    let colours = *palette(cx);
    let value = value.into();
    let label = label.into();
    filled(id, colours.raised, colours.hover, cx)
        .h_auto()
        .min_h(ui_appearance::row(px(32.), cx))
        .w_full()
        .px(px(10.))
        .py(px(6.))
        .rounded_none()
        .border_b_1()
        .border_color(colours.control)
        .accessibility_label(format!("{label}: {value}"))
        .child(
            div()
                .h_flex()
                .w_full()
                .gap_2()
                .children(picture)
                .child(div().flex_1().min_w_0().whitespace_normal().child(value))
                .child(
                    icon(icons::DOWN)
                        .size_4()
                        .flex_none()
                        .text_color(colours.muted),
                ),
        )
}

/// Opens a menu of the options, with the chosen one checked.
pub fn pick<T: Clone + PartialEq + 'static>(
    button: Button,
    options: Vec<(SharedString, T)>,
    chosen: Option<T>,
    choose: impl Fn(T, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let choose = std::rc::Rc::new(choose);
    button.dropdown_menu(move |menu, _, _| {
        options
            .iter()
            .fold(menu.scrollable(true), |menu, (name, value)| {
                let (choose, value) = (choose.clone(), value.clone());
                menu.item(
                    PopupMenuItem::new(name.clone())
                        .checked(Some(&value) == chosen.as_ref())
                        .on_click(move |_, window, cx| choose(value.clone(), window, cx)),
                )
            })
    })
}

/// Opens the editor of what stands beside it.
pub fn pencil(id: &'static str, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .icon(icon(icons::EDIT))
        .accessibility_label(label)
        .tooltip(label)
}

/// The buttons of a dialog that are not its main one.
pub fn dialog_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    let colours = *palette(cx);
    filled(id, colours.dialog_button, colours.dialog_button_hover, cx).label(label.into())
}

/// Whether the dialog that is being answered closes already. Its buttons still
/// work while it goes, and nothing may be done twice.
pub fn is_closing(window: &mut Window, cx: &mut App) -> bool {
    !window.has_active_dialog(cx)
}

pub fn cancel(cx: &App) -> Button {
    dialog_button("cancel", "Cancel", cx).on_click(|_, window, cx| window.close_dialog(cx))
}

/// One of a few large choices in a dialog.
pub fn choice(
    id: impl Into<ElementId>,
    picture: Icon,
    label: impl Into<SharedString>,
    chosen: bool,
    cx: &App,
) -> Button {
    let colours = *palette(cx);
    let label = label.into();
    let (colour, hover) = if chosen {
        (colours.selected, colours.selected)
    } else {
        (colours.dialog_button, colours.dialog_button_hover)
    };
    filled(id, colour, hover, cx)
        .h(ui_appearance::row(px(44.), cx))
        .px_3()
        .accessibility_label(label.clone())
        .child(
            div()
                .h_flex()
                .w_full()
                .gap(px(10.))
                .child(picture.size_5())
                .child(div().font_weight(FontWeight::SEMIBOLD).child(label)),
        )
}

pub fn switch(id: impl Into<ElementId>, label: impl Into<SharedString>, is_on: bool) -> Switch {
    Switch::new(id).checked(is_on).accessibility_label(label)
}

/// A few choices side by side, of which one holds.
pub fn segments<T: Copy + PartialEq + 'static>(
    label: &'static str,
    options: &[(&'static str, T)],
    chosen: T,
    choose: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> Div {
    let colours = *palette(cx);
    let buttons = options.iter().map(|(name, value)| {
        let (name, value) = (*name, *value);
        let is_chosen = value == chosen;
        let (colour, hover, text) = if is_chosen {
            (colours.selected, colours.selected, colours.text)
        } else {
            (colours.raised, colours.hover, colours.muted)
        };
        let choose = choose.clone();
        let id = ElementId::Name(format!("{label}-{name}").into());
        filled(id, colour, hover, cx)
            .text_color(text)
            .h(ui_appearance::row(px(26.), cx))
            .px_3()
            .label(name)
            .toggled(is_chosen)
            .when(is_chosen, |this| this.font_weight(FontWeight::SEMIBOLD))
            .on_click(move |_, window, cx| choose(value, window, cx))
    });
    div().flex().child(
        div()
            .id(label)
            .role(Role::Group)
            .aria_label(label)
            .flex()
            .p(px(2.))
            .rounded_md()
            .bg(colours.raised)
            .children(buttons),
    )
}

/// How something is doing, in a word and a picture.
pub fn state(picture: &[u8], colour: Hsla, text: impl Into<SharedString>) -> Div {
    div()
        .h_flex()
        .gap(px(7.))
        .text_color(colour)
        .child(icon(picture).size_4().flex_none())
        .child(div().min_w_0().child(text.into()))
}

/// Text to run or save elsewhere. `name` says what is copied.
pub fn code(name: impl Into<SharedString>, text: String, cx: &App) -> Div {
    let name = name.into();
    let colours = *palette(cx);
    let line_height = ui_appearance::text(px(18.), cx);
    let lines = text.lines().map(|line| {
        let line = SharedString::from(line.to_owned());
        div().min_h(line_height).child(line)
    });
    div()
        .flex()
        .items_center()
        .gap_2()
        .py_3()
        .pl(px(14.))
        .pr_3()
        .rounded_md()
        .bg(colours.code)
        .child(
            div()
                .id(ElementId::Name(name.clone()))
                .test_support()
                .role(Role::Code)
                .aria_label(SharedString::from(text.clone()))
                .flex_1()
                .min_w_0()
                .font_family(theme::code_font(cx))
                .text_size(theme::small_text(cx))
                .children(lines),
        )
        .child(
            Clipboard::new(ElementId::Name(format!("copy-{name}").into()))
                .accessibility_label(format!("Copy {name}"))
                .value(text),
        )
}

/// A cell that takes its share of the width of a row.
pub fn cell(share: f32) -> Div {
    div()
        .h_flex()
        .gap(px(7.))
        .min_w_0()
        .flex_basis(px(0.))
        .flex_grow(share)
        .overflow_hidden()
}

/// Opens the menu of the thing that `label` names.
pub fn more(id: impl Into<ElementId>, label: impl std::fmt::Display) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .icon(icon(icons::MORE))
        .accessibility_label(format!("More for {label}"))
        .tooltip("More")
}

pub fn dialog_footer() -> Div {
    div().h_flex().justify_end().gap_2()
}

/// What a dialog is about.
pub enum DialogTitle {
    Text(SharedString),
    /// The words, and then the thing they are about with its picture.
    About(&'static str, &'static [u8], SharedString),
    /// The name of a command.
    Command(SharedString),
    HarnessOn {
        harness: HarnessId,
        name: SharedString,
        machine: SharedString,
    },
    /// Changes while the dialog is open.
    Changing(std::rc::Rc<dyn Fn(&App) -> Div>),
}

impl From<&'static str> for DialogTitle {
    fn from(text: &'static str) -> Self {
        Self::Text(text.into())
    }
}

impl From<String> for DialogTitle {
    fn from(text: String) -> Self {
        Self::Text(text.into())
    }
}

impl DialogTitle {
    fn name(&self) -> Option<SharedString> {
        match self {
            Self::Text(text) | Self::Command(text) => Some(text.clone()),
            Self::About(words, _, name) => Some(format!("{words} {name}").into()),
            Self::HarnessOn { name, machine, .. } => Some(format!("{name} on {machine}").into()),
            Self::Changing(_) => None,
        }
    }

    fn show(&self, cx: &App) -> Div {
        let colours = *palette(cx);
        let title = div()
            .text_size(theme::dialog_title(cx))
            .font_weight(FontWeight::SEMIBOLD);
        match self {
            Self::Text(text) => title.child(text.clone()),
            Self::Changing(draw) => title.child(draw(cx)),
            Self::Command(name) => title
                .font_family(theme::code_font(cx))
                .font_weight(FontWeight::NORMAL)
                .child(name.clone()),
            Self::About(words, picture, name) => {
                let (front, behind) = (colours.text, colours.dialog_button);
                let about = named(icon(picture), name.clone(), front, behind, cx);
                title
                    .h_flex()
                    .flex_wrap()
                    .gap(px(9.))
                    .child(*words)
                    .child(about)
            }
            Self::HarnessOn {
                harness,
                name,
                machine,
            } => {
                let (front, behind) = agent_colours(harness.as_str(), &colours);
                let picture = agent_icon(harness.as_str(), cx);
                let harness = named(picture, name.clone(), front, behind, cx);
                let (front, behind) = (colours.accent, colours.selected);
                let picture = icon(icons::MACHINE);
                let machine = named(picture, machine.clone(), front, behind, cx);
                title
                    .h_flex()
                    .flex_wrap()
                    .gap(px(9.))
                    .child(harness)
                    .child("on")
                    .child(machine)
            }
        }
    }
}

/// The name of a thing with its picture, in the title of a dialog.
fn named(picture: Icon, name: SharedString, front: Hsla, behind: Hsla, cx: &App) -> Div {
    div()
        .h_flex()
        .gap_2()
        .h(ui_appearance::row(px(30.), cx))
        .pl(px(9.))
        .pr(px(11.))
        .rounded(px(7.))
        .bg(behind)
        .text_color(front)
        .text_size(ui_appearance::text(px(15.), cx))
        .child(picture.size_4())
        .child(name)
}

/// A dialog around a view that draws its own fields and buttons. `submit` runs
/// when Enter is pressed in a field.
pub fn open_dialog(
    title: impl Into<DialogTitle>,
    width: Pixels,
    view: impl Into<AnyView>,
    submit: impl Fn(&mut Window, &mut App) + 'static,
    on_close: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    open_dialog_that_resizes(title, move |_| width, view, submit, on_close, window, cx);
}

/// A dialog whose width can change while it is open.
pub fn open_dialog_that_resizes(
    title: impl Into<DialogTitle>,
    width: impl Fn(&App) -> Pixels + 'static,
    view: impl Into<AnyView>,
    submit: impl Fn(&mut Window, &mut App) + 'static,
    on_close: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let title = std::rc::Rc::new(title.into());
    let view = view.into();
    let submit = std::rc::Rc::new(submit);
    let on_close = std::rc::Rc::new(on_close);
    window.open_dialog(cx, move |dialog, _, cx| {
        let colours = *palette(cx);
        let submit = submit.clone();
        let on_close = on_close.clone();
        let content = match title.name() {
            Some(name) => {
                let content = div().child(view.clone());
                spoken(content, "dialog-content", Role::Group, name).into_any_element()
            }
            None => view.clone().into_any_element(),
        };
        dialog
            .title(title.show(cx))
            .w(width(cx))
            .centered()
            .bg(colours.dialog)
            .text_size(theme::text_size(cx))
            .border_0()
            .close_button(false)
            .overlay_closable(false)
            .on_ok(move |_, window, cx| {
                submit(window, cx);
                false
            })
            .on_close(move |_, _, cx| on_close(cx))
            .child(content)
    });
}

pub fn busy(button: Button, busy: bool) -> Button {
    button
        .loading(busy)
        .when(busy, |button| button.disabled(true))
}

/// A strip above a page that says what is wrong with all of it.
pub fn banner(
    id: &'static str,
    text: impl Into<SharedString>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Alert)
        .aria_label(text.clone())
        .h_flex()
        .flex_none()
        .gap(px(10.))
        .px(px(20.))
        .py(px(9.))
        .bg(colours.banner)
        .text_color(colours.on_banner)
        .child(icon(icons::WARNING).size_4().flex_none())
        .child(div().flex_1().min_w_0().child(text))
}

/// From millionths of a dollar.
pub fn dollars(price: u64) -> String {
    format!("${}.{:02}", price / 1_000_000, price % 1_000_000 / 10_000)
}

/// The clock of the settings, which is in UTC for every machine.
pub fn now() -> ZonedDateTime {
    Timestamp::now().to_zoned_datetime(TimeZone::UTC)
}

/// Asks before something is deleted.
pub fn confirm_delete(
    name: &str,
    consequence: String,
    window: &mut Window,
    cx: &mut App,
    delete: impl Fn(&mut App) + 'static,
) {
    let title = format!("Delete “{name}”?");
    confirm(title, consequence, "Delete", window, cx, delete);
}

/// "atlas, orion and willow".
pub fn all_of(names: &[String]) -> String {
    match names {
        [names @ .., last] if !names.is_empty() => format!("{} and {last}", names.join(", ")),
        names => names.concat(),
    }
}

/// Asks before something is done that is hard to undo.
pub fn confirm(
    title: String,
    consequence: String,
    action: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
    act: impl Fn(&mut App) + 'static,
) {
    let answer = move |is_confirmed: bool, _: &mut Window, cx: &mut App| {
        if is_confirmed {
            act(cx);
        }
    };
    confirm_or(title, consequence, action, window, cx, answer);
}

/// As [`confirm`], for a question whose refusal matters too: `answer` hears `true` for
/// the action, and `false` for Cancel and Escape.
pub fn confirm_or(
    title: String,
    consequence: String,
    action: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
    answer: impl Fn(bool, &mut Window, &mut App) + 'static,
) {
    let action = action.into();
    let answer = std::rc::Rc::new(answer);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let (confirmed, cancelled) = (answer.clone(), answer.clone());
        dialog
            .centered()
            .title(title.clone())
            .description(consequence.clone())
            .ok_text(action.clone())
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                confirmed(true, window, cx);
                true
            })
            .on_cancel(move |_, window, cx| {
                cancelled(false, window, cx);
                true
            })
    });
}

pub fn list_width(window: &Window) -> Pixels {
    if is_narrow(window) {
        px(148.)
    } else {
        px(240.)
    }
}

/// The names of what a page shows one of.
pub fn list_of(
    title: &'static str,
    add: Option<Button>,
    entries: Vec<ObservedElement<Stateful<Div>>>,
    window: &Window,
    cx: &App,
) -> Div {
    let colours = *palette(cx);
    div()
        .v_flex()
        .flex_none()
        .w(list_width(window))
        .h_full()
        .bg(colours.list)
        .child(header(title, cx).pl(px(18.)).pr_3().children(add))
        .child(
            div()
                .id(title)
                .role(Role::Navigation)
                .aria_label(title)
                .v_flex()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap(px(1.))
                .px_2()
                .children(entries),
        )
}

pub fn list_entry(
    id: String,
    name: String,
    picture: Option<AnyElement>,
    is_shown: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    div()
        .id(ElementId::Name(id.into()))
        .test_support()
        .role(Role::Link)
        .aria_label(SharedString::from(name.clone()))
        .aria_selected(is_shown)
        .focusable()
        .tab_index(0)
        .h_flex()
        .gap_2()
        .flex_none()
        .min_h(ui_appearance::row(px(34.), cx))
        .px(px(10.))
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .hover(|style| style.bg(colours.hover))
        .focus_visible(|style| style.bg(colours.hover))
        .when(is_shown, |this| {
            this.bg(colours.selected).font_weight(FontWeight::SEMIBOLD)
        })
        .children(picture)
        .child(whole("name", name))
}

/// Text beside something else that is never cut off: it goes on in the next line.
pub fn whole(id: &'static str, text: impl Into<SharedString>) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .flex_1()
        .min_w_0()
        .child(text.into())
}

pub fn add_button(label: &'static str) -> Button {
    Button::new("add")
        .ghost()
        .small()
        .icon(icon(icons::ADD))
        .accessibility_label(label)
        .tooltip(label)
}
