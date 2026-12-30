//! Finding memories for the person. Every word has to be the start of a word of
//! the memory.

use std::ops::Range;

use gpui_kit::{
    component::{StyledExt, input::Input},
    *,
};
use memory_protocol::memory::Memory;
use ui_appearance::{list_entry, palette, row, typing_edge};

use crate::{
    icons::{self, icon},
    inline,
    widgets::{nothing, small, tile},
    window::{Layout, MemoriesWindow},
    words::{filed, short_day},
};

pub fn words(query: &str) -> Vec<String> {
    places(query)
        .map(|place| query[place].to_lowercase())
        .collect()
}

impl MemoriesWindow {
    pub(crate) fn search(&self, layout: Layout, window: &Window, cx: &Context<Self>) -> AnyElement {
        const MOST: usize = 200;
        let query = self.query.read(cx).value();
        let words = words(&query);
        let memories = self.memories.read(cx);
        let all = memories.everything().memories.values();
        let found = find(&words, all.filter(|memory| memory.forgotten.is_none()));
        let nothing = (found.is_empty() && !words.is_empty())
            .then(|| nothing(format!("Nothing found for “{}”", query.trim()), cx));
        let now = self.now();
        let rows = found.into_iter().take(MOST).map(|memory| {
            let (shown, code) = inline::split_code(&memory.text);
            let found = marks(&words, &shown);
            let id = memory.id;
            let place = filed(&memory.filed);
            list_entry(
                ElementId::Name(format!("found-{id}").into()),
                format!("{shown} {place}"),
                self.selected == Some(id),
                cx,
            )
            .text_color(palette(cx).text)
            .items_start()
            .gap_3()
            .mx(px(12.))
            .px(px(12.))
            .py(px(9.))
            .child(tile(memory.filed.place, memories, cx))
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(inline::show(shown, code, found, cx))
                    .child(small(place, cx)),
            )
            .child(small(short_day(memory.learned.at, &now), cx).flex_none())
            .on_click(cx.listener(move |this, _, window, cx| this.open(id, window, cx)))
        });
        let rows: Vec<_> = rows.collect();
        let colours = *palette(cx);
        let content = div()
            .h_flex()
            .h(row(px(38.), cx))
            .mx(px(24.))
            .mb_2()
            .pl_3()
            .rounded(px(8.))
            .bg(colours.raised)
            .child(
                icon(icons::SEARCH)
                    .size(px(17.))
                    .flex_none()
                    .text_color(colours.muted),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.query)
                        .appearance(false)
                        .aria_label("Search memories"),
                ),
            );
        let is_typing = self.query.focus_handle(cx).is_focused(window);
        let field = typing_edge(content, is_typing, false, cx);
        div()
            .v_flex()
            .size_full()
            .child(self.page_bar("Search", None, None, layout, cx))
            .child(field)
            .children(nothing)
            .child(
                div()
                    .id("found")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb(px(24.))
                    .children(rows),
            )
            .into_any_element()
    }
}

/// Newest first.
pub fn find<'a>(words: &[String], memories: impl Iterator<Item = &'a Memory>) -> Vec<&'a Memory> {
    if words.is_empty() {
        return Vec::new();
    }

    let found = memories.filter(|memory| {
        let filed = &memory.filed;
        let text = format!("{} {} {}", memory.text, filed.subject, filed.heading);
        let known = self::words(&text);
        words
            .iter()
            .all(|word| known.iter().any(|known| known.starts_with(word)))
    });
    let mut found: Vec<&Memory> = found.collect();
    found.sort_by_key(|memory| std::cmp::Reverse((memory.learned.at, memory.id)));
    found
}

/// Where the text has the start of a word that is searched for.
pub fn marks(words: &[String], text: &str) -> Vec<Range<usize>> {
    let marks = places(text).filter_map(|place| {
        let known = text[place.clone()].to_lowercase();
        let longest = words.iter().filter(|word| known.starts_with(*word));
        let length = longest.map(|word| word.chars().count()).max()?;
        let mut letters = text[place.clone()].char_indices();
        let end = letters
            .nth(length)
            .map_or(place.end, |(at, _)| place.start + at);
        Some(place.start..end)
    });
    marks.collect()
}

fn places(text: &str) -> impl Iterator<Item = Range<usize>> {
    let words = text.split(|character: char| !character.is_alphanumeric());
    let words = words.filter(|word| !word.is_empty());
    words.map(|word| {
        let start = word.as_ptr() as usize - text.as_ptr() as usize;
        start..start + word.len()
    })
}
