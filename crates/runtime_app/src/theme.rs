//! The sizes of this app's boards. Colours come from `ui_appearance`.

use gpui_kit::{App, Pixels, SharedString, component::ActiveTheme, px};
use ui_appearance::{Sizes, text};

pub const BRAND: u32 = 0x7ccba0;

/// The controls of gpui-component take their sizes from the size of text: their
/// own text is 7/8 of it, and their height twice.
pub const SIZES: Sizes = Sizes {
    text: px(15.),
    code: px(12.),
};

pub fn text_size(cx: &App) -> Pixels {
    text(px(13.), cx)
}

pub fn small_text(cx: &App) -> Pixels {
    text(px(12.), cx)
}

pub fn page_title(cx: &App) -> Pixels {
    text(px(17.), cx)
}

pub fn dialog_title(cx: &App) -> Pixels {
    text(px(16.), cx)
}

/// One of three choices side by side, which are all this wide.
pub fn choice_width(cx: &App) -> Pixels {
    text(px(196.), cx)
}

pub fn code_font(cx: &App) -> SharedString {
    cx.theme().mono_font_family.clone()
}
