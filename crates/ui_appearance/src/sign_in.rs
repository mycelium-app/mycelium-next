//! Signing in somewhere with the person's own browser.

use gpui_kit::{
    App, ClipboardItem, Div, FontWeight, IntoElement, ParentElement, Pixels, Role, SharedString,
    Styled,
    component::{Icon, StyledExt, button::Button, clipboard::Clipboard, spinner::Spinner},
    div,
    prelude::FluentBuilder,
    px,
};

use crate::{
    controls::{main_button, quiet_button},
    spoken::spoken,
    theme::{palette, text},
};

const SMALL: Pixels = px(12.);

/// Shows that something is done that takes a moment.
pub fn working(id: &'static str, said: &'static str, cx: &App) -> impl IntoElement + use<> {
    let content = div()
        .h_flex()
        .gap_2()
        .text_color(palette(cx).muted)
        .child(Spinner::new())
        .child(said);
    spoken(content, id, Role::Status, said)
}

/// What a person does to sign in with their browser: open the page at `address`,
/// and enter `code` there if it has one.
pub fn sign_in_steps(address: &str, code: Option<&str>, cx: &App) -> Div {
    let (to_open, to_copy) = (address.to_owned(), address.to_owned());
    let is_web = ["https://", "http://"]
        .iter()
        .any(|scheme| address.starts_with(scheme));
    let open = main_button("open-page", "Open sign-in page", cx);
    let open = with_picture(open, include_bytes!("../icons/open.svg"))
        .on_click(move |_, _, cx| cx.open_url(&to_open));
    let copy = quiet_button("copy-link", "Copy link", cx);
    let copy = with_picture(copy, include_bytes!("../icons/copy.svg")).on_click(move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(to_copy.clone()));
    });
    let buttons = div()
        .h_flex()
        .flex_wrap()
        .gap_2()
        .when(is_web, |this| this.child(open))
        .child(copy);
    div()
        .v_flex()
        .gap_4()
        .child(step("1. Open this page and approve", buttons, cx))
        .children(code.map(|code| step("2. Enter this code there", to_enter(code, cx), cx)))
}

fn step(said: &'static str, content: Div, cx: &App) -> Div {
    let said = div()
        .text_size(text(SMALL, cx))
        .text_color(palette(cx).muted)
        .child(said);
    div().v_flex().gap(px(5.)).child(said).child(content)
}

fn to_enter(code: &str, cx: &App) -> Div {
    let code = SharedString::from(code.to_owned());
    let shown = div()
        .text_size(text(px(20.), cx))
        .font_weight(FontWeight::SEMIBOLD)
        .child(code.clone());
    div()
        .h_flex()
        .gap_2()
        .child(spoken(shown, "code-to-enter", Role::Status, code.clone()))
        .child(
            Clipboard::new("copy-code")
                .accessibility_label("Copy code")
                .value(code),
        )
}

fn with_picture(button: Button, picture: &[u8]) -> Button {
    button.icon(Icon::default().data(picture))
}
