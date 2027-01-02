//! The page of a subject, and its menu.

use gpui_kit::{
    component::{
        StyledExt,
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use memory_protocol::{
    memory::{Memory, MemoryId, Place},
    message::Request,
};
use ui_appearance::{confirm, icon_button, list_entry, palette, text};

use crate::{
    form::{JoinForm, RenameForm},
    icons::{self, icon},
    inline,
    window::{Layout, MemoriesWindow},
    words,
};

const WIDEST: Pixels = px(700.);

impl MemoriesWindow {
    pub(crate) fn subject(
        &self,
        place: Place,
        name: &str,
        layout: Layout,
        cx: &Context<Self>,
    ) -> AnyElement {
        let known = self.memories.read(cx);
        let memories = known.everything().memories.values();
        let memories = memories.filter(|memory| {
            let filed = &memory.filed;
            memory.forgotten.is_none() && filed.place == place && filed.subject == name
        });
        let mut memories: Vec<&Memory> = memories.collect();
        memories.sort_by_key(|memory| (memory.learned.at, memory.id));
        let is_by_age = self.by_age.contains(&(place, name.to_owned()));
        if is_by_age {
            memories.reverse();
        }

        let mut headings: Vec<(&str, Vec<&Memory>)> = Vec::new();
        for memory in memories.iter().copied() {
            let heading = memory.filed.heading.as_str();
            let known = headings.iter_mut().find(|(known, _)| *known == heading);
            match known {
                Some((_, memories)) => memories.push(memory),
                None => headings.push((heading, vec![memory])),
            }
        }

        let headings: Vec<_> = headings
            .into_iter()
            .map(|(heading, memories)| self.heading(heading, &memories, cx))
            .collect();
        let ids: Vec<MemoryId> = memories.iter().map(|memory| memory.id).collect();
        let has_others = known.subjects(place).len() > 1;
        let menu = self.subject_menu(place, name.to_owned(), ids, is_by_age, has_others, cx);
        let (picture, colour) = icons::of_subject(place, name, palette(cx).dark);
        let picture = icon(picture).when_some(colour, Styled::text_color);
        let id = ElementId::Name(format!("subject-{place:?}-{name}").into());
        div()
            .v_flex()
            .size_full()
            .child(self.page_bar(name, Some(picture), Some(menu), layout, cx))
            .child(
                div().id(id).flex_1().min_h_0().overflow_y_scroll().child(
                    div()
                        .v_flex()
                        .w_full()
                        .max_w(WIDEST)
                        .px(px(24.))
                        .pb(px(24.))
                        .children(headings),
                ),
            )
            .into_any_element()
    }

    fn heading(&self, name: &str, memories: &[&Memory], cx: &Context<Self>) -> Div {
        let title = SharedString::from(name.to_owned());
        let memories = memories.iter().map(|memory| self.item(memory, cx));
        div()
            .v_flex()
            .child(
                div()
                    .id(ElementId::Name(format!("heading-{name}").into()))
                    .test_support()
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(title.clone())
                    .mt(px(18.))
                    .mb(px(6.))
                    .text_size(text(px(15.), cx))
                    .font_bold()
                    .child(title),
            )
            .children(memories)
    }

    fn item(&self, memory: &Memory, cx: &Context<Self>) -> AnyElement {
        let id = memory.id;
        let (shown, code) = inline::split_code(&memory.text);
        let is_open = self.selected == Some(id);
        let changed = words::last_changed(memory, &self.now());
        let colours = palette(cx);
        list_entry(
            ElementId::Name(format!("memory-{id}").into()),
            format!("{shown} {changed}"),
            is_open,
            cx,
        )
        .text_color(palette(cx).text)
        .items_start()
        .gap(px(9.))
        .px(px(6.))
        .py(px(5.))
        .rounded(px(6.))
        .line_height(text(px(22.), cx))
        .child(
            div()
                .flex_none()
                .size(px(5.))
                .mt((text(px(22.), cx) - px(5.)) / 2.)
                .rounded_full()
                .bg(palette(cx).muted),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(inline::show(shown, code, Vec::new(), cx)),
        )
        .child(
            div()
                .flex_none()
                .ml(px(15.))
                .text_size(text(px(12.5), cx))
                .text_color(if is_open { colours.soft } else { colours.muted })
                .child(changed),
        )
        .on_click(cx.listener(move |this, _, window, cx| this.open(id, window, cx)))
        .into_any_element()
    }

    fn subject_menu(
        &self,
        place: Place,
        name: String,
        ids: Vec<MemoryId>,
        is_by_age: bool,
        has_others: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let view = cx.entity();
        icon_button("subject-menu", icons::MORE, format!("More for {name}"), cx)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let act = |act: fn(&mut Self, Place, &str, &mut Window, &mut Context<Self>)| {
                    let (view, name) = (view.clone(), name.clone());
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        view.update(cx, |this, cx| act(this, place, &name, window, cx));
                    }
                };
                let new = PopupMenuItem::new("New memory")
                    .icon(icon(icons::ADD))
                    .on_click(act(|this, _, _, window, cx| this.new_memory(window, cx)));
                let rename = PopupMenuItem::new("Rename")
                    .icon(icon(icons::EDIT))
                    .on_click(act(|_, place, name, window, cx| {
                        RenameForm::open(place, name, window, cx);
                    }));
                let by_age = PopupMenuItem::new("Newest first")
                    .icon(icon(icons::LIST))
                    .checked(is_by_age)
                    .on_click(act(|this, place, name, _, cx| {
                        let subject = (place, name.to_owned());
                        if !this.by_age.remove(&subject) {
                            this.by_age.insert(subject);
                        }

                        cx.notify();
                    }));
                let join = PopupMenuItem::new("Join with another subject")
                    .icon(icon(icons::JOIN))
                    .disabled(!has_others)
                    .on_click(act(|this, place, name, window, cx| {
                        JoinForm::open(this, place, name, window, cx);
                    }));
                let (view, name, ids) = (view.clone(), name.clone(), ids.clone());
                let forget = PopupMenuItem::new(format!("Forget all {}", ids.len()))
                    .danger()
                    .icon(icon(icons::BIN))
                    .on_click(move |_, window, cx| {
                        let (view, ids) = (view.clone(), ids.clone());
                        confirm(
                            format!("Forget all {} memories in {name}?", ids.len()),
                            "You can bring them back within 30 days.",
                            "Forget",
                            window,
                            cx,
                            move |_, cx| {
                                let request = Request::Forget { ids: ids.clone() };
                                view.update(cx, |this, cx| this.ask(request, cx));
                            },
                        );
                    });
                menu.min_w(px(250.))
                    .item(new)
                    .item(rename)
                    .item(by_age)
                    .item(join)
                    .separator()
                    .item(forget)
            })
            .into_any_element()
    }
}
