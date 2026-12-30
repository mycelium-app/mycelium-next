//! An image on screen: small in a message, and as large as the window on its own.

use gpui_kit::{
    component::{ActiveTheme, StyledExt, WindowExt, button::Button},
    *,
};
use ui_appearance::spoken;

use crate::images::Picture;

const LONGEST_SIDE: Pixels = px(280.);
const AROUND: Pixels = px(48.);
const FAILED: &str = "This image can't be shown";

/// The images of a message, each of which opens at full size. `id` is that of
/// the message.
pub fn pictures(id: &ElementId, pictures: &[Picture], cx: &App) -> Div {
    let count = pictures.len();
    let shown = pictures.iter().enumerate().map(|(place, picture)| {
        let opened = picture.clone();
        let (width, height) = small_size(picture);
        let name: SharedString = match count {
            1 => "Image".into(),
            _ => format!("Image {} of {count}", place + 1).into(),
        };
        let label = match count {
            1 => "Open image".to_owned(),
            _ => format!("Open image {} of {count}", place + 1),
        };
        div()
            .id(ElementId::NamedChild(
                std::sync::Arc::new(id.clone()),
                format!("image-{place}").into(),
            ))
            .test_support()
            .role(Role::Button)
            .aria_label(SharedString::from(label))
            .focusable()
            .tab_index(0)
            .rounded(px(9.))
            .overflow_hidden()
            .cursor_pointer()
            .hover(|style| style.opacity(0.85))
            .focus_visible(|style| style.opacity(0.7))
            .child(
                img(picture.image())
                    .w(width)
                    .h(height)
                    .object_fit(ObjectFit::Contain)
                    .with_fallback(|| div().p_3().child(FAILED).into_any_element()),
            )
            .on_click(move |_, window, cx| open(opened.clone(), name.clone(), window, cx))
    });
    let shown: Vec<_> = shown.collect();
    div()
        .flex()
        .flex_wrap()
        .gap(px(10.))
        .text_color(cx.theme().muted_foreground)
        .children(shown)
}

/// Known before the image is decoded, so that nothing moves when it shows.
fn small_size(picture: &Picture) -> (Pixels, Pixels) {
    let Ok((width, height)) = picture.size() else {
        return (LONGEST_SIDE, LONGEST_SIDE / 4.);
    };

    let longest = LONGEST_SIDE.as_f32();
    let scale = (longest / width.max(height) as f32).min(1.);
    (px(width as f32 * scale), px(height as f32 * scale))
}

fn open(picture: Picture, name: SharedString, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, window, cx| {
        let room = window.viewport_size();
        let (width, height) = (room.width - AROUND * 2., room.height - AROUND * 3.);
        let image = div().flex().justify_center().child(
            img(picture.image())
                .object_fit(ObjectFit::ScaleDown)
                .with_fallback(|| div().child(FAILED).into_any_element())
                .max_w_full()
                .max_h(height),
        );
        let content = div()
            .v_flex()
            .gap_3()
            .child(spoken(image, "full-size-image", Role::Image, name.clone()))
            .child(
                div().flex().justify_end().child(
                    Button::new("close-image")
                        .label("Close")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            );
        dialog
            .w(width)
            .border_0()
            .bg(cx.theme().background)
            .close_button(false)
            .child(spoken(
                content,
                "full-size",
                Role::Group,
                "Image at full size",
            ))
    });
}
