use std::borrow::Cow;

use gpui_kit::App;

pub(crate) const TEXT: &str = "Inter";
pub(crate) const CODE: &str = "JetBrains Mono";

const FILES: [&[u8]; 8] = [
    include_bytes!("../fonts/Inter-Regular.ttf"),
    include_bytes!("../fonts/Inter-Italic.ttf"),
    include_bytes!("../fonts/Inter-SemiBold.ttf"),
    include_bytes!("../fonts/Inter-SemiBoldItalic.ttf"),
    include_bytes!("../fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../fonts/JetBrainsMono-Italic.ttf"),
    include_bytes!("../fonts/JetBrainsMono-SemiBold.ttf"),
    include_bytes!("../fonts/JetBrainsMono-SemiBoldItalic.ttf"),
];

pub(crate) fn add(cx: &App) {
    let added = cx
        .text_system()
        .add_fonts(FILES.map(Cow::Borrowed).to_vec());

    if let Err(error) = added {
        log::error!("The app's own fonts cannot be used: {error:#}");
    }
}
