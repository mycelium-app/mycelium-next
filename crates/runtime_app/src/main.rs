use std::env;

use anyhow::Context as _;
use gpui_kit::{component::TitleBar, *};
use runtime_app::{
    instance,
    network::Network,
    theme,
    window::{Page, SettingsWindow, Start},
};
use runtime_protocol::client;

fn main() -> anyhow::Result<()> {
    env_logger::init();
    let arguments: Vec<String> = env::args().skip(1).collect();
    let start = Start::from_arguments(&arguments)?;
    let folder = client::runtime_folder().context(
        "XDG_RUNTIME_DIR is not set, so there is no place to find Mycelium Runtime. Set it, or MYCELIUM_RUNTIME_RUNTIME_DIR",
    )?;
    let instance = match instance::open(&folder, &arguments) {
        Ok(Some(instance)) => Some(instance),
        Ok(None) => return Ok(()),
        Err(error) => {
            log::warn!("this window opens beside any other one: {error}");
            None
        }
    };
    let (connection, updates) = runtime_client::open(
        client::socket_in(&folder),
        runtime_client::program(runtime_client::SERVER),
    )?;
    let look = ui_appearance::default_file()
        .context("Set HOME, so that there is a place to keep how the app looks")?;
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            ui_appearance::init(look, theme::SIZES, cx);
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            let network = cx.new(|cx| Network::new(connection, updates, cx));
            let options = WindowOptions {
                app_id: Some("runtime_app".to_owned()),
                window_min_size: Some(size(px(760.), px(480.))),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    let mut settings = SettingsWindow::new(network, Page::default(), window, cx);
                    settings.show(start, window, cx);
                    if let Some(instance) = instance {
                        settings.follow(instance, window, cx);
                    }

                    settings
                })
            })
            .detach_and_log_err(cx);
        });

    Ok(())
}
