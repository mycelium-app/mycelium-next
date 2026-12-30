//! Dialogs with a form, and questions.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, AnyView, App, Div, FontWeight, IntoElement, ParentElement, Pixels, Role,
    SharedString, Stateful, Styled, Window,
    base::ObservedElement,
    component::{
        StyledExt, WindowExt,
        button::Button,
        dialog::{DialogContent, DialogId},
        scroll::ScrollableElement,
    },
    div,
    prelude::FluentBuilder,
    px, rems,
};

use crate::{
    controls::{delete_button, focus_line_inside, quiet_button, small_icon_button},
    spoken::spoken,
    theme::{palette, text},
};

/// The width of a dialog that names no other.
pub const USUAL_DIALOG: Pixels = px(480.);
/// The width of a dialog whose form does not fit the usual one.
pub const WIDE_DIALOG: Pixels = px(560.);
/// The width of a dialog with two panes side by side.
pub const TWO_PANE_DIALOG: Pixels = px(840.);
const PADDING: Pixels = px(16.);
/// What scrolls cuts off what is outside it, so a focus line needs room in it.
const LINE_ROOM: Pixels = px(4.);

/// The kit names a dialog for screen readers only after a title it draws
/// itself, in one size. That title keeps to one line, and the content with the
/// title of the boards covers it. These are the heights to cover, with the gap
/// behind them.
const KIT_TITLE: f32 = 1.25 + 0.5;
const KIT_TITLE_AND_DESCRIPTION: f32 = 1.25 + 0.25 + 1.25 + 0.5;

type Draw = Rc<dyn Fn(&App) -> AnyElement>;

/// A dialog around a view that draws its own fields and buttons.
pub struct FormDialog {
    name: Rc<dyn Fn(&App) -> SharedString>,
    title: Option<Draw>,
    width: Rc<dyn Fn(&App) -> Pixels>,
    on_close: Rc<dyn Fn(&mut App)>,
    closes_easily: bool,
}

impl FormDialog {
    /// `name` is its title, and what a screen reader calls it.
    pub fn new(name: impl Into<SharedString>) -> Self {
        let name = name.into();
        Self::that_renames(move |_| name.clone())
    }

    /// As [`Self::new`], with a name that can change while it is open.
    pub fn that_renames(name: impl Fn(&App) -> SharedString + 'static) -> Self {
        Self {
            name: Rc::new(name),
            title: None,
            width: Rc::new(|_| USUAL_DIALOG),
            on_close: Rc::new(|_| ()),
            closes_easily: false,
        }
    }

    /// Draws the title in another way than as the name.
    pub fn title<E: IntoElement>(mut self, draw: impl Fn(&App) -> E + 'static) -> Self {
        self.title = Some(Rc::new(move |cx| draw(cx).into_any_element()));
        self
    }

    pub fn width(self, width: Pixels) -> Self {
        self.width_that_changes(move |_| width)
    }

    pub fn width_that_changes(mut self, width: impl Fn(&App) -> Pixels + 'static) -> Self {
        self.width = Rc::new(width);
        self
    }

    /// Adds a cross, and lets a click outside close it. For a dialog in which
    /// nothing typed can be lost.
    pub fn that_closes_easily(mut self) -> Self {
        self.closes_easily = true;
        self
    }

    /// `on_close` runs when Escape, the cross or a click outside closes it. A
    /// button of the view that closes it does its own part.
    pub fn on_close(mut self, on_close: impl Fn(&mut App) + 'static) -> Self {
        self.on_close = Rc::new(on_close);
        self
    }

    /// `submit` runs when Enter is pressed in a field. The first control gets
    /// the focus, unless the caller focuses another one after this.
    pub fn open(
        self,
        view: impl Into<AnyView>,
        submit: impl Fn(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) -> DialogId {
        let view = view.into();
        let submit = Rc::new(submit);
        window.open_dialog(cx, move |dialog, _, cx| {
            let name = (self.name)(cx);
            let (view, title) = (view.clone(), self.title.clone());
            let (submit, on_close) = (submit.clone(), self.on_close.clone());
            let shown = name.clone();
            let on_cross = self.closes_easily.then(|| on_close.clone());
            surface(dialog, cx)
                .title(name)
                .w((self.width)(cx))
                .centered()
                .close_button(false)
                .overlay_closable(self.closes_easily)
                .on_ok(move |_, window, cx| {
                    submit(window, cx);
                    false
                })
                .on_close(move |_, _, cx| on_close(cx))
                .content(move |content, _, cx| {
                    let title = match &title {
                        Some(draw) => draw(cx),
                        None => shown.clone().into_any_element(),
                    };
                    let cross = on_cross.clone().map(|on_close| cross(on_close, cx));
                    let body = div()
                        .v_flex()
                        .size_full()
                        .overflow_y_scrollbar()
                        .p(LINE_ROOM)
                        .child(view.clone());
                    covering(content, KIT_TITLE, cx)
                        .gap(px(14.) - LINE_ROOM)
                        .child(
                            heading(shown.clone(), title, cx)
                                .when(cross.is_some(), |it| it.pr(px(32.))),
                        )
                        .child(div().flex_1().overflow_hidden().mx(-LINE_ROOM).child(body))
                        .children(cross)
                })
        })
    }
}

/// Asks before something is done that is hard to undo. `action` is the verb of
/// the question.
pub fn confirm(
    question: impl Into<SharedString>,
    consequence: impl Into<SharedString>,
    action: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
    act: impl Fn(&mut Window, &mut App) + 'static,
) -> DialogId {
    let answer = move |is_confirmed: bool, window: &mut Window, cx: &mut App| {
        if is_confirmed {
            act(window, cx);
        }
    };
    confirm_or(question, consequence, action, window, cx, answer)
}

/// As [`confirm`], for a question whose refusal matters too: `answer` hears
/// `true` for the action, and `false` for Cancel and Escape.
pub fn confirm_or(
    question: impl Into<SharedString>,
    consequence: impl Into<SharedString>,
    action: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
    answer: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> DialogId {
    let (question, consequence, action) = (question.into(), consequence.into(), action.into());
    let answer = Rc::new(answer);
    window.open_alert_dialog(cx, move |dialog, _, cx| {
        let answers = |is_confirmed: bool| {
            let answer = answer.clone();
            move |window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                answer(is_confirmed, window, cx);
            }
        };
        let (refuse, escape, accept) = (answers(false), answers(false), answers(true));
        let footer = footer()
            .child(
                quiet_button("cancel", "Cancel", cx)
                    .on_click(move |_, window, cx| refuse(window, cx)),
            )
            .child(
                delete_button("ok", action.clone(), cx)
                    .on_click(move |_, window, cx| accept(window, cx)),
            );
        let (shown, consequence) = (question.clone(), consequence.clone());
        surface(dialog, cx)
            .title(question.clone())
            .description(consequence.clone())
            .width(USUAL_DIALOG)
            .centered()
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, window, cx| {
                escape(window, cx);
                false
            })
            .footer(footer)
            .content(move |content, _, cx| {
                covering(content, KIT_TITLE_AND_DESCRIPTION, cx)
                    .gap(px(10.))
                    .child(heading(shown.clone(), shown.clone(), cx))
                    .child(
                        div().flex_1().overflow_hidden().child(
                            div()
                                .v_flex()
                                .size_full()
                                .overflow_y_scrollbar()
                                .text_color(palette(cx).soft)
                                .child(consequence.clone()),
                        ),
                    )
            })
            .pb(PADDING)
    })
}

/// The buttons at the foot of a dialog. They stand 16 below the fields when
/// those are 14 apart.
pub fn dialog_footer(main: Button, cx: &App) -> Div {
    let cancel = quiet_button("cancel", "Cancel", cx);
    footer()
        .mt(px(2.))
        .child(cancel.on_click(|_, window, cx| window.close_dialog(cx)))
        .child(main)
}

/// As [`dialog_footer`], for a dialog with other buttons.
pub fn footer() -> Div {
    div().h_flex().flex_wrap().justify_end().gap(px(8.))
}

/// The last one that Tab reaches, so that a dialog starts in its first field.
fn cross(on_close: Rc<dyn Fn(&mut App)>, cx: &App) -> Div {
    let picture = include_bytes!("../icons/close.svg");
    let button = small_icon_button("close", picture, "Close", cx);
    let button = focus_line_inside(button, cx).on_click(move |_, window, cx| {
        on_close(cx);
        window.close_dialog(cx);
    });
    div().absolute().top_0().right(PADDING).child(button)
}

fn surface<T: Styled>(dialog: T, cx: &App) -> T {
    dialog
        .pt(PADDING)
        .pb(PADDING - LINE_ROOM)
        .bg(palette(cx).dialog)
        .border_0()
        .rounded(px(14.))
        .text_size(text(px(14.), cx))
        .line_height(rems(1.25))
        .whitespace_nowrap()
}

fn covering(content: DialogContent, height: f32, cx: &App) -> DialogContent {
    let colours = *palette(cx);
    content
        .mt(rems(-height))
        .min_h_0()
        .rounded_none()
        .bg(colours.dialog)
        .text_color(colours.text)
        .line_height(text(px(20.), cx))
        .whitespace_normal()
}

fn heading(
    name: SharedString,
    title: impl IntoElement,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    spoken(div(), "dialog-heading", Role::Heading, name)
        .flex_none()
        .text_size(text(px(17.), cx))
        .line_height(text(px(24.), cx))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title)
}
