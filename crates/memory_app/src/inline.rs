//! The text of a memory, with its code and what was searched for.

use std::ops::Range;

use gpui_kit::{
    App, HighlightStyle, SharedString, StyledText, combine_highlights, component::ActiveTheme,
};
use ui_appearance::palette;

/// The text without the backticks around code, and where that code is.
pub fn split_code(text: &str) -> (String, Vec<Range<usize>>) {
    let mut shown = String::new();
    let mut code = Vec::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('`') {
        shown.push_str(before);
        let inside = after.split_once('`');
        let inside = inside.filter(|(inside, _)| !inside.is_empty() && !inside.contains('\n'));
        match inside {
            Some((inside, after)) => {
                let start = shown.len();
                shown.push_str(inside);
                code.push(start..shown.len());
                rest = after;
            }
            None => {
                shown.push('`');
                rest = after;
            }
        }
    }

    shown.push_str(rest);
    (shown, code)
}

/// `found` are places in the text without its backticks.
pub fn show(
    text: impl Into<SharedString>,
    code: Vec<Range<usize>>,
    found: Vec<Range<usize>>,
    cx: &App,
) -> StyledText {
    let colours = palette(cx);
    let font = cx.theme().mono_font_family.clone();
    let behind_code = HighlightStyle {
        background_color: Some(colours.code),
        ..HighlightStyle::default()
    };
    let behind_found = HighlightStyle {
        background_color: Some(colours.banner),
        color: Some(colours.on_banner),
        ..HighlightStyle::default()
    };
    let fonts: Vec<_> = code
        .iter()
        .map(|place| (place.clone(), font.clone()))
        .collect();
    let code = code.into_iter().map(|place| (place, behind_code));
    let found = found.into_iter().map(|place| (place, behind_found));
    StyledText::new(text)
        .with_highlights(combine_highlights(code, found))
        .with_font_family_overrides(fonts)
}
