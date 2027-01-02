//! Notices about what was done, and what did not work.

use gpui_kit::{
    AnyElement, App, IntoElement, Length, ParentElement, Pixels, Role, SharedString,
    StatefulInteractiveElement, Styled, Window,
    component::{
        ActiveTheme, StyledExt,
        notification::{Notification, NotificationType},
    },
    div, rems,
};

use crate::spoken::spoken;

/// Says what did not work and why. A screen reader hears `title` as its name and
/// `reason` as its description, which the kit's own title and message leave out.
/// The notice is never wider than its window.
pub fn failure_notice(
    title: impl Into<SharedString>,
    reason: impl Into<SharedString>,
) -> Notification {
    let (title, reason) = (title.into(), reason.into());
    notice(NotificationType::Error, move || {
        let content = div()
            .v_flex()
            .text_sm()
            .line_height(rems(1.25))
            .child(div().font_semibold().child(title.clone()))
            .child(reason.clone());
        spoken(content, "failure", Role::Alert, title.clone())
            .aria_description(reason.clone())
            .into_any_element()
    })
}

/// Says what was done, for some seconds. The notice is never wider than its window.
pub fn done_notice(says: impl Into<SharedString>) -> Notification {
    let says = says.into();
    notice(NotificationType::Success, move || {
        let content = div().text_sm().line_height(rems(1.25)).child(says.clone());
        spoken(content, "done", Role::Status, says.clone()).into_any_element()
    })
}

fn notice(kind: NotificationType, content: impl Fn() -> AnyElement + 'static) -> Notification {
    let notice = Notification::new().with_type(kind).border_0();
    notice.content(move |notice, window, cx| {
        let style = notice.style();
        style.size.width = Some(Length::Auto);
        style.margin.left = Some(width_outside(window, cx).into());
        content()
    })
}

fn width_outside(window: &Window, cx: &App) -> Pixels {
    let settings = &cx.theme().notification;
    let needed = settings.margins.left + settings.width + settings.margins.right;
    (needed - window.fully_visible_bounds().size.width).max(Pixels::ZERO)
}
