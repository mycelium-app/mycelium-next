//! The chats of one age in the list of chats.

use gpui_kit::{
    component::{
        Collapsible, StyledExt,
        sidebar::{SidebarItem, SidebarMenu, SidebarMenuItem},
        tooltip::Tooltip,
    },
    *,
};
use ui_appearance::{palette, row, text};

const ROW: Pixels = px(32.);

#[derive(Clone)]
pub struct Section {
    pub heading: SharedString,
    pub chats: Vec<SidebarMenuItem>,
    /// The name of each chat's group, or nothing if there are no groups.
    pub groups: Vec<SharedString>,
    /// Nothing is above it to keep a distance from.
    pub is_first: bool,
}

impl Collapsible for Section {
    fn collapsed(self, _: bool) -> Self {
        self
    }

    fn is_collapsed(&self) -> bool {
        false
    }
}

impl SidebarItem for Section {
    fn render(
        self,
        id: impl Into<ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let height = row(ROW, cx);
        let id = id.into();
        let list = format!("{id}-chats");
        let heading_size = text(px(12.), cx);
        let muted = palette(cx).muted;
        let chats = self.chats.into_iter().map(|chat| chat.min_h(height));
        let chats = SidebarMenu::new().gap_0().children(chats);
        let chats = chats.render(list, window, cx);
        let names = self.groups.into_iter().enumerate().map(|(index, name)| {
            div()
                .id(index)
                .w_full()
                .h(height)
                .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
        });
        let names = div().absolute().top_0().left_0().w(px(30.)).children(names);
        div()
            .id(id)
            .test_support()
            .role(Role::Group)
            .aria_label(self.heading.clone())
            .v_flex()
            .child(
                div()
                    .px_2()
                    .pt(if self.is_first { px(0.) } else { px(18.) })
                    .pb(px(5.))
                    .text_size(heading_size)
                    .font_semibold()
                    .text_color(muted)
                    .child(self.heading),
            )
            .child(div().relative().child(chats).child(names))
    }
}
