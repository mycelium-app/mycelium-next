//! What was forgotten and can still be brought back.

use std::cmp::Reverse;

use gpui_kit::{component::StyledExt, *};
use memory_protocol::{memory::Memory, message::Request};
use ui_appearance::quiet_button;

use crate::{
    inline,
    widgets::{nothing, small, tile},
    window::{Layout, MemoriesWindow},
    words,
};

impl MemoriesWindow {
    pub(crate) fn forgotten(&self, layout: Layout, cx: &Context<Self>) -> AnyElement {
        let memories = self.memories.read(cx);
        let all = memories.everything().memories.values();
        let forgotten = all.filter_map(|memory| Some((memory.forgotten.as_ref()?.at, memory)));
        let mut forgotten: Vec<(_, &Memory)> = forgotten.collect();
        forgotten.sort_by_key(|(at, memory)| Reverse((*at, memory.id)));
        let nothing = forgotten
            .is_empty()
            .then(|| nothing("Nothing forgotten", cx));
        let now = self.now();
        let rows = forgotten.into_iter().map(|(_, memory)| {
            let (shown, code) = inline::split_code(&memory.text);
            let id = memory.id;
            let note = words::forgotten(memory, &now, memories).unwrap_or_default();
            let bring_back = quiet_button(
                ElementId::Name(format!("bring-back-{id}").into()),
                "Bring back",
                cx,
            )
            .flex_none()
            .accessibility_label(format!("Bring back: {shown}"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.ask(Request::BringBack { id }, cx);
            }));
            div()
                .id(ElementId::Name(format!("forgotten-{id}").into()))
                .test_support()
                .role(Role::ListItem)
                .aria_label(format!("{shown} {note}"))
                .flex()
                .items_start()
                .flex_none()
                .gap_3()
                .px(px(24.))
                .py(px(9.))
                .child(tile(memory.filed.place, memories, cx))
                .child(
                    div()
                        .v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(inline::show(shown, code, Vec::new(), cx))
                        .child(small(note, cx)),
                )
                .child(bring_back)
        });
        let rows: Vec<_> = rows.collect();
        div()
            .v_flex()
            .size_full()
            .child(self.page_bar("Forgotten", None, None, layout, cx))
            .child(
                div()
                    .id("forgotten")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb(px(24.))
                    .children(nothing)
                    .children(rows),
            )
            .into_any_element()
    }
}
