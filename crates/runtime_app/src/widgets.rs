//! The parts that several pages draw.

use std::rc::Rc;

use gpui_kit::{
    base::ObservedElement,
    component::{
        Disableable, Icon, StyledExt, WindowExt,
        button::{Button, ButtonVariants},
        clipboard::Clipboard,
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use runtime_protocol::{id::HarnessId, node_looks::NodeLook};
use ui_appearance::{
    FormDialog, agent_colours, agent_icon, confirm, filled_button, icon_button, node_symbol,
    palette,
};

use crate::{
    icons::{self, icon},
    theme,
};

/// The least width in which a page has room beside the names of all pages.
const ROOMY: Pixels = px(980.);

/// Whether the window has no room for the names of the pages.
pub fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < ROOMY
}

/// The title of a page, with room for its actions behind it.
pub fn header(title: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .h_flex()
        .flex_none()
        .gap_2()
        .h(px(56.))
        .px(px(20.))
        .child(page_title(title, cx).truncate())
        .child(div().flex_1())
}

/// As [`header`], with a badge right after the title. Nothing in it is cut off: what
/// does not fit goes to the next line.
pub fn header_with(
    title: impl Into<SharedString>,
    badge: Option<impl IntoElement>,
    cx: &App,
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .flex_none()
        .gap_2()
        .min_h(px(56.))
        .py_2()
        .px(px(20.))
        .child(page_title(title, cx))
        .children(badge)
        .child(div().flex_1())
}

/// The name of a page, for a page that draws the rest of its top itself.
pub fn page_title(title: impl Into<SharedString>, cx: &App) -> ObservedElement<Stateful<Div>> {
    let title = title.into();
    div()
        .id("page-title")
        .test_support()
        .role(Role::Heading)
        .aria_label(title.clone())
        .text_size(theme::page_title(cx))
        .font_weight(FontWeight::SEMIBOLD)
        .min_w_0()
        .child(title)
}

/// A short word about the thing whose name it follows.
pub fn badge(text: &'static str, is_selected: bool, cx: &App) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let (behind, front) = if is_selected {
        (colours.accent.opacity(0.2), colours.text)
    } else {
        (colours.chip, colours.muted)
    };
    div()
        .id("badge")
        .test_support()
        .h_flex()
        .flex_none()
        .h(ui_appearance::row(px(20.), cx))
        .px(px(6.))
        .rounded(px(5.))
        .bg(behind)
        .text_color(front)
        .text_size(ui_appearance::text(px(11.), cx))
        .font_weight(FontWeight::MEDIUM)
        .child(text)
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

/// The name of one of `count` controls that would have the same one.
pub fn numbered(label: &'static str, at: usize, count: usize) -> SharedString {
    if count == 1 {
        return label.into();
    }

    format!("{label} {}", at + 1).into()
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

/// Whether the dialog that is being answered closes already. Its buttons still
/// work while it goes, and nothing may be done twice.
pub fn is_closing(window: &mut Window, cx: &mut App) -> bool {
    !window.has_active_dialog(cx)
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
    filled_button(id, colour, hover, colours.text, cx)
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

/// A few choices side by side, of which one holds. `width` is the room each of
/// them gets, and `can_change` is whether the person may pick another.
pub fn segments<T: Copy + PartialEq + 'static>(
    label: impl Into<SharedString>,
    options: &[(&'static str, T)],
    chosen: T,
    width: Option<Pixels>,
    can_change: bool,
    choose: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> Div {
    let colours = *palette(cx);
    let label = label.into();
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
        filled_button(id, colour, hover, text, cx)
            .h(ui_appearance::row(px(26.), cx))
            .px_3()
            .when_some(width, |this, width| this.w(width))
            .label(name)
            .toggled(is_chosen)
            .disabled(!can_change)
            .when(is_chosen, |this| this.font_weight(FontWeight::SEMIBOLD))
            .on_click(move |_, window, cx| choose(value, window, cx))
    });
    div().flex().child(
        div()
            .id(ElementId::Name(label.clone()))
            .test_support()
            .role(Role::Group)
            .aria_label(label.clone())
            .flex()
            .flex_wrap()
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
pub fn more(id: impl Into<ElementId>, label: impl std::fmt::Display, cx: &App) -> Button {
    icon_button(id, icons::MORE, format!("More for {label}"), cx)
}

/// What an entry of a menu does that opens a dialog. `open` runs once the menu is
/// closed and what opened it has the keyboard again, which gets it back from the
/// dialog too.
pub fn after_menu(
    open: impl Fn(&mut Window, &mut App) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let open = Rc::new(open);
    move |_, window, cx| {
        let open = open.clone();
        window.defer(cx, move |window, cx| {
            window.defer(cx, move |window, cx| open(window, cx));
        });
    }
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
        look: NodeLook,
    },
    /// Changes while the dialog is open: its name, and how it is drawn.
    Changing(Rc<dyn Fn(&App) -> SharedString>, Rc<dyn Fn(&App) -> Div>),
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
    /// The dialog that this title opens, named and drawn as the title says.
    pub fn form(self) -> FormDialog {
        match self {
            Self::Text(text) => FormDialog::new(text),
            Self::Changing(name, draw) => {
                FormDialog::that_renames(move |cx| name(cx)).title(move |cx| draw(cx))
            }
            Self::Command(name) => {
                let said = name.clone();
                FormDialog::new(said).title(move |cx| command(cx, &name))
            }
            Self::About(words, picture, name) => {
                let said = format!("{words} {name}");
                FormDialog::new(said).title(move |cx| about(cx, words, picture, &name))
            }
            Self::HarnessOn {
                harness,
                name,
                machine,
                look,
            } => {
                let said = format!("{name} on {machine}");
                FormDialog::new(said)
                    .title(move |cx| harness_on(cx, &harness, &name, &machine, &look))
            }
        }
    }
}

fn command(cx: &App, name: &SharedString) -> Div {
    div()
        .font_family(theme::code_font(cx))
        .font_weight(FontWeight::NORMAL)
        .child(name.clone())
}

fn about(cx: &App, words: &'static str, picture: &'static [u8], name: &SharedString) -> Div {
    let colours = *palette(cx);
    let (front, behind) = (colours.text, colours.dialog_button);
    let about = named(icon(picture), name.clone(), front, behind, cx);
    div()
        .h_flex()
        .flex_wrap()
        .gap(px(9.))
        .child(words)
        .child(about)
}

fn harness_on(
    cx: &App,
    harness: &HarnessId,
    name: &SharedString,
    machine: &SharedString,
    look: &NodeLook,
) -> Div {
    let colours = *palette(cx);
    let (front, behind) = agent_colours(harness.as_str(), &colours);
    let picture = agent_icon(harness.as_str(), cx);
    let harness = named(picture, name.clone(), front, behind, cx);
    let (front, behind) = (colours.accent, colours.selected);
    let picture = node_symbol(&look.icon, &look.colour, cx);
    let machine = named(picture, machine.clone(), front, behind, cx);
    div()
        .h_flex()
        .flex_wrap()
        .gap(px(9.))
        .child(harness)
        .child("on")
        .child(machine)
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

pub fn banner_button(id: &'static str, label: &'static str, cx: &App) -> Button {
    Button::new(id)
        .link()
        .label(label)
        .text_color(palette(cx).on_banner)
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
    let question = format!("Delete “{name}”?");
    confirm(question, consequence, "Delete", window, cx, move |_, cx| {
        delete(cx);
    });
}

/// "atlas, orion and willow".
pub fn all_of(names: &[String]) -> String {
    match names {
        [names @ .., last] if !names.is_empty() => format!("{} and {last}", names.join(", ")),
        names => names.concat(),
    }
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

/// Something in the list of a page. The name of the one that is shown is bold.
pub fn list_entry(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    is_shown: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    ui_appearance::list_entry(id, label, is_shown, cx)
        .when(is_shown, |this| this.font_weight(FontWeight::SEMIBOLD))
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
