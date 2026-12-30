//! Names for screen readers.

use gpui_kit::{
    Div, ElementId, InteractiveElement, Role, SharedString, Stateful, StatefulInteractiveElement,
    TestSupportExt, base::ObservedElement,
};

/// Gives content a role and a name for screen readers.
pub fn spoken(
    content: Div,
    id: impl Into<ElementId>,
    role: Role,
    label: impl Into<SharedString>,
) -> ObservedElement<Stateful<Div>> {
    let content = content.id(id).test_support();
    content.role(role).aria_label(label.into())
}
