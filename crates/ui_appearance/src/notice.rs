//! Notices about what did not work.

use gpui_kit::{
    IntoElement, ParentElement, Role, SharedString, StatefulInteractiveElement, Styled,
    component::{
        StyledExt,
        notification::{Notification, NotificationType},
    },
    div, rems,
};

use crate::spoken::spoken;

/// Says what did not work and why. A screen reader hears `title` as its name and
/// `reason` as its description, which the kit's own title and message leave out.
pub fn failure_notice(
    title: impl Into<SharedString>,
    reason: impl Into<SharedString>,
) -> Notification {
    let (title, reason) = (title.into(), reason.into());
    let notice = Notification::new().with_type(NotificationType::Error);
    notice.border_0().content(move |_, _, _| {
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
