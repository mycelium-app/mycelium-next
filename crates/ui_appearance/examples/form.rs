//! Shows the form in a window, on its own settings file:
//! `cargo run -p ui_appearance --example form -- /tmp/appearance.json`

use std::{env, path::PathBuf};

use gpui_kit::{
    AppContext, Bounds, Context, IntoElement, ParentElement, Render, Styled, Window, WindowBounds,
    WindowOptions, div, px, size,
};
use ui_appearance::{AppearanceForm, Sizes, palette};

struct Page;

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .px_5()
            .bg(palette(cx).background)
            .child(AppearanceForm::on_page())
    }
}

fn main() {
    let file = env::args().nth(1).map(PathBuf::from);
    let file = file.expect("Give the settings file to use");
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        let sizes = Sizes {
            text: px(13.),
            code: px(12.),
        };
        ui_appearance::init(file, sizes, cx);
        let bounds = Bounds::centered(None, size(px(860.), px(480.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..WindowOptions::default()
        };
        gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Page)).detach();
    });
}
