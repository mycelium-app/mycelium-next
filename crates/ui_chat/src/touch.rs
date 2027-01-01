//! What an app on a phone shows otherwise than on a desktop: controls that fit a finger,
//! and sheets from the bottom in place of menus.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use gpui_kit::{
    component::{
        ActiveTheme, Icon, IconName, Sizable, StyledExt,
        button::{Button, ButtonVariants},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::id::MachineId;
use ui_appearance::{Appearance, appearance, change, focus_line_inside, palette, text};

use crate::rows;

/// The least height of what a finger presses.
pub const PRESSED: Pixels = px(48.);
/// The size to name to a round button of the kit, which draws its icon at three quarters of it.
pub const KIT_SIZE: Pixels = px(32.);
pub const ROW: Pixels = px(52.);
const HEADER: Pixels = px(56.);
/// How long something can be undone. The menu still has the way back afterwards.
const UNDO_FOR: Duration = Duration::from_secs(8);
/// How long it takes something to slide in.
pub const SLIDE: Duration = Duration::from_millis(200);

struct Touch {
    machine: MachineId,
    sheet: Option<Open>,
    undo: Option<Undo>,
}

impl Global for Touch {}

struct Undo {
    says: SharedString,
    act: Act,
    _ends: Task<()>,
}

#[derive(Clone)]
struct Open {
    draw: Rc<dyn Fn(&App) -> Sheet>,
    focus: FocusHandle,
}

/// What can be chosen, under the names of what it is chosen for.
pub struct Sheet {
    name: SharedString,
    rows: Vec<Row>,
}

#[allow(
    clippy::large_enum_variant,
    reason = "nearly every row is an entry, so a box would save nothing"
)]
enum Row {
    Heading(SharedString),
    Entry(Box<Entry>),
}

pub type Act = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct Entry {
    name: SharedString,
    detail: Option<SharedString>,
    icon: Option<Icon>,
    is_chosen: Option<bool>,
    is_on: Option<bool>,
    is_quiet: bool,
    act: Act,
}

impl Entry {
    pub fn new(
        name: impl Into<SharedString>,
        act: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            detail: None,
            icon: None,
            is_chosen: None,
            is_on: None,
            is_quiet: false,
            act: Rc::new(act),
        }
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// One of several, with a tick if it is the one that is chosen now.
    pub fn chosen(mut self, is_chosen: bool) -> Self {
        self.is_chosen = Some(is_chosen);
        self
    }

    /// Something that is on or off. The sheet stays open when it is switched.
    pub fn switch(mut self, is_on: bool) -> Self {
        self.is_on = Some(is_on);
        self
    }

    pub fn quiet(mut self) -> Self {
        self.is_quiet = true;
        self
    }

    fn draw(self, index: usize, cx: &App) -> AnyElement {
        let colours = *palette(cx);
        let mut label = self.name.to_string();
        if let Some(detail) = &self.detail {
            label = format!("{label}, {detail}");
        }

        let role = match (self.is_on, self.is_chosen) {
            (Some(_), _) => Role::Switch,
            (None, Some(_)) => Role::RadioButton,
            (None, None) => Role::Button,
        };
        let state = self.is_on.or(self.is_chosen);
        let tick = self.is_chosen.map(|is_chosen| {
            div().size(px(24.)).flex_none().when(is_chosen, |this| {
                this.child(
                    Icon::new(IconName::Check)
                        .size(px(24.))
                        .text_color(colours.accent),
                )
            })
        });
        let (act, stays) = (self.act, self.is_on.is_some());
        let row = div()
            .id(("sheet-entry", index))
            .test_support()
            .role(role)
            .aria_label(SharedString::from(label))
            .when_some(state, |this, state| {
                this.aria_toggled(if state { Toggled::True } else { Toggled::False })
            })
            .focusable()
            .tab_index(0)
            .cursor_pointer()
            .h_flex()
            .flex_none()
            .w_full()
            .gap_4()
            .min_h(ROW)
            .px(px(24.))
            .py_2()
            .hover(|style| style.bg(colours.dialog_button))
            .when(self.is_quiet, |this| this.text_color(colours.muted))
            .children(tick)
            .children(self.icon.map(|icon| icon.size(px(24.)).flex_none()))
            .child(div().flex_1().min_w_0().child(self.name))
            .children(self.detail.map(|detail| {
                div()
                    .flex_none()
                    .max_w(relative(0.5))
                    .truncate()
                    .text_size(text(px(14.), cx))
                    .text_color(colours.muted)
                    .child(detail)
            }))
            .children(self.is_on.map(|is_on| switch(is_on, cx)))
            .on_click(move |_, window, cx| {
                if !stays {
                    close_sheet(window, cx);
                }

                act(window, cx);
            });
        focus_line_inside(row, cx).into_any_element()
    }
}

impl Sheet {
    /// `name` is what a screen reader says when it opens.
    pub fn new(name: impl Into<SharedString>) -> Self {
        Self {
            name: name.into(),
            rows: Vec::new(),
        }
    }

    pub fn heading(mut self, name: impl Into<SharedString>) -> Self {
        self.rows.push(Row::Heading(name.into()));
        self
    }

    pub fn entry(mut self, entry: Entry) -> Self {
        self.rows.push(Row::Entry(Box::new(entry)));
        self
    }

    pub fn entries(self, entries: impl IntoIterator<Item = Entry>) -> Self {
        entries.into_iter().fold(self, Self::entry)
    }
}

/// Makes the app one for a phone, which is this machine of the network.
pub fn init(machine: MachineId, cx: &mut App) {
    cx.set_global(Touch {
        machine,
        sheet: None,
        undo: None,
    });
}

pub fn is_on(cx: &App) -> bool {
    cx.has_global::<Touch>()
}

/// The phone itself. `None` on a desktop.
pub fn machine(cx: &App) -> Option<&MachineId> {
    let touch = cx.try_global::<Touch>()?;
    Some(&touch.machine)
}

/// Opens a sheet, which is drawn again with everything around it. The keyboard goes away.
pub fn open_sheet(draw: impl Fn(&App) -> Sheet + 'static, window: &mut Window, cx: &mut App) {
    let focus = cx.focus_handle();
    focus.focus(window, cx);
    cx.global_mut::<Touch>().sheet = Some(Open {
        draw: Rc::new(draw),
        focus,
    });
    window.refresh();
}

pub fn has_sheet(cx: &App) -> bool {
    let touch = cx.try_global::<Touch>();
    touch.is_some_and(|touch| touch.sheet.is_some())
}

/// Returns whether one was open.
pub fn close_sheet(window: &mut Window, cx: &mut App) -> bool {
    if !is_on(cx) {
        return false;
    }

    let sheet = cx.global_mut::<Touch>().sheet.take();
    window.refresh();
    sheet.is_some()
}

/// The open sheet over the whole window. The app puts it above everything else.
pub fn sheet(window: &Window, cx: &App) -> Option<AnyElement> {
    let open = cx.try_global::<Touch>()?.sheet.clone()?;
    let sheet = (open.draw)(cx);
    let colours = *palette(cx);
    let rows = sheet.rows.into_iter().enumerate();
    let rows: Vec<AnyElement> = rows
        .map(|(index, row)| match row {
            Row::Entry(entry) => entry.draw(index, cx),
            Row::Heading(name) => heading(name, cx),
        })
        .collect();
    let handle = div()
        .flex_none()
        .w(px(32.))
        .h(px(4.))
        .mx_auto()
        .mb_2()
        .rounded(px(2.))
        .bg(colours.muted);
    let content = div()
        .id("sheet")
        .test_support()
        .track_focus(&open.focus)
        .role(Role::Dialog)
        .aria_label(sheet.name)
        .occlude()
        .absolute()
        .left_0()
        .right_0()
        .v_flex()
        .max_h(window.viewport_size().height * 0.85)
        .pt_3()
        .pb(window.insets().effective().bottom.max(px(16.)))
        .rounded_t(px(28.))
        .bg(colours.raised)
        .on_key_down(|event, window, cx| {
            if event.keystroke.key == "escape" {
                close_sheet(window, cx);
                cx.stop_propagation();
            }
        })
        .child(handle)
        .child(
            div()
                .id("sheet-rows")
                .v_flex()
                .min_h_0()
                .overflow_y_scroll()
                .children(rows),
        )
        .with_animation(
            "slide",
            Animation::new(SLIDE).with_easing(ease_out_quint()),
            |this, shown| this.bottom(px(-120.) * (1. - shown)),
        );
    let layer = div()
        .absolute()
        .inset_0()
        .child(scrim("sheet-scrim", |window, cx| {
            close_sheet(window, cx);
        }))
        .child(content);
    Some(layer.into_any_element())
}

/// How a phone brings a file to the document that the person chose.
type Saver = fn(&Path) -> Result<(), String>;

struct HowToSave(Saver);

impl Global for HowToSave {}

pub fn set_saver(saver: Saver, cx: &mut App) {
    cx.set_global(HowToSave(saver));
}

/// Call it after a file was written to a path of `App::prompt_for_new_path`. On a phone that
/// path only stands for the document that the person chose, and the file gets there now. An
/// error is for the person, and this can be called again.
pub fn finish_saving(path: PathBuf, cx: &App) -> Task<Result<(), String>> {
    match cx.try_global::<HowToSave>() {
        Some(HowToSave(saver)) => {
            let saver = *saver;
            cx.background_executor().spawn(async move { saver(&path) })
        }
        None => Task::ready(Ok(())),
    }
}

/// Says what was done, with a button that undoes it, for some seconds.
pub fn offer_undo(
    says: impl Into<SharedString>,
    act: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let ends = window.spawn(cx, async move |cx| {
        cx.background_executor().timer(UNDO_FOR).await;
        cx.update(end_undo).ok();
    });
    cx.global_mut::<Touch>().undo = Some(Undo {
        says: says.into(),
        act: Rc::new(act),
        _ends: ends,
    });
    window.refresh();
}

fn end_undo(window: &mut Window, cx: &mut App) {
    cx.global_mut::<Touch>().undo = None;
    window.refresh();
}

/// What can be undone now. Put it at the bottom of a page that is `relative`.
pub fn undo(cx: &App) -> Option<AnyElement> {
    let undo = cx.try_global::<Touch>()?.undo.as_ref()?;
    let colours = *palette(cx);
    let act = undo.act.clone();
    let button = div()
        .id("undo")
        .test_support()
        .role(Role::Button)
        .aria_label("Undo")
        .focusable()
        .tab_index(0)
        .cursor_pointer()
        .h_flex()
        .flex_none()
        .min_h(PRESSED)
        .px(px(14.))
        .rounded(px(12.))
        .hover(|style| style.bg(colours.hover))
        .text_color(colours.accent)
        .font_semibold()
        .child("Undo")
        .on_click(move |_, window, cx| {
            end_undo(window, cx);
            act(window, cx);
        });
    let bar = div()
        .id("undo-bar")
        .test_support()
        .role(Role::Status)
        .aria_label(undo.says.clone())
        .occlude()
        .absolute()
        .left_3()
        .right_3()
        .bottom(px(84.))
        .h_flex()
        .min_h(ROW)
        .pl(px(18.))
        .pr(px(6.))
        .rounded(px(14.))
        .bg(colours.dialog_button)
        .child(div().flex_1().min_w_0().child(undo.says.clone()))
        .child(focus_line_inside(button, cx));
    Some(bar.into_any_element())
}

/// Darkens what is behind something that slid in. A press on it does `close`.
pub fn scrim(
    id: &'static str,
    close: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .occlude()
        .bg(hsla(0., 0., 0., 0.67))
        .on_click(move |_, window, cx| close(window, cx))
}

/// Makes a button of a question fill its part of the row, on a phone.
pub fn fill(button: Button, cx: &App) -> Button {
    button.when(is_on(cx), |button| {
        button.h_auto().min_h(PRESSED).flex_1().rounded(px(12.))
    })
}

/// The top of a page: the way back, its name and what else it does.
pub fn header(
    before: Option<Button>,
    name: SharedString,
    after: impl IntoIterator<Item = Button>,
    cx: &App,
) -> Div {
    let has_button = before.is_some();
    div()
        .h_flex()
        .flex_none()
        .min_h(HEADER)
        .px_1()
        .when(!has_button, |this| this.pl(px(20.)))
        .gap_1()
        .children(before)
        .child(
            div()
                .id("title")
                .test_support()
                .role(Role::Heading)
                .aria_level(1)
                .aria_label(name.clone())
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(text(px(19.), cx))
                .font_semibold()
                .child(name),
        )
        .children(after)
}

/// A button with only an icon.
pub fn round_button(
    id: impl Into<ElementId>,
    picture: &[u8],
    label: impl Into<SharedString>,
) -> Button {
    Button::new(id)
        .ghost()
        .with_size(KIT_SIZE)
        .size(PRESSED)
        .rounded(px(24.))
        .icon(rows::icon(picture))
        .accessibility_label(label)
}

/// A page with the way back from it.
pub fn page(
    name: &'static str,
    back: Button,
    rows: impl IntoIterator<Item = impl IntoElement>,
    cx: &App,
) -> Stateful<Div> {
    div()
        .id(name)
        .role(Role::Main)
        .v_flex()
        .size_full()
        .child(header(Some(back), name.into(), None, cx))
        .child(
            div()
                .id("page-rows")
                .v_flex()
                .min_h_0()
                .overflow_y_scroll()
                .children(rows),
        )
}

/// A row with what is chosen, which opens a sheet to choose another.
pub fn setting<T: Copy + PartialEq + 'static>(
    name: &'static str,
    values: Vec<T>,
    of: fn(&mut Appearance) -> &mut T,
    label: fn(T) -> &'static str,
    cx: &App,
) -> AnyElement {
    let colours = *palette(cx);
    let chosen = move |cx: &App| *of(&mut appearance(cx));
    let value = label(chosen(cx));
    let sheet = move |cx: &App| {
        let entries = values.iter().map(|value| {
            let value = *value;
            Entry::new(label(value), move |_, cx| {
                change(cx, |appearance| *of(appearance) = value);
            })
            .chosen(chosen(cx) == value)
        });
        Sheet::new(name).heading(name).entries(entries)
    };
    let row = div()
        .id(name)
        .test_support()
        .role(Role::Button)
        .aria_label(SharedString::from(format!("{name}: {value}")))
        .focusable()
        .tab_index(0)
        .cursor_pointer()
        .h_flex()
        .w_full()
        .gap_3()
        .min_h(px(60.))
        .px(px(20.))
        .hover(|style| style.bg(colours.hover))
        .child(div().flex_1().child(name))
        .child(
            div()
                .text_size(text(px(15.), cx))
                .text_color(colours.muted)
                .child(value),
        )
        .child(Icon::new(IconName::ChevronDown).size(px(18.)))
        .on_click(move |_, window, cx| open_sheet(sheet.clone(), window, cx));
    focus_line_inside(row, cx).into_any_element()
}

fn heading(name: SharedString, cx: &App) -> AnyElement {
    div()
        .flex_none()
        .px(px(24.))
        .pt_3()
        .pb_1()
        .text_size(text(px(14.), cx))
        .font_semibold()
        .text_color(cx.theme().muted_foreground)
        .child(name)
        .into_any_element()
}

fn switch(is_on: bool, cx: &App) -> impl IntoElement + use<> {
    let colours = *palette(cx);
    let (track, knob) = if is_on {
        (colours.accent, colours.on_accent)
    } else {
        (colours.switch_off, colours.text)
    };
    div()
        .h_flex()
        .flex_none()
        .w(px(44.))
        .h(px(26.))
        .px(px(3.))
        .rounded(px(13.))
        .bg(track)
        .when(is_on, Styled::justify_end)
        .child(div().size(px(20.)).rounded(px(10.)).bg(knob))
}
