use std::{env, rc::Rc};

use anyhow::Context as _;
use gpui_kit::{component::TitleBar, *};
use jiff::{Timestamp, tz::TimeZone};
use memory_app::{
    memories::Memories,
    mycelium,
    window::{self, MemoriesWindow, Programs},
};
use memory_protocol::memory::MemoryId;
use runtime_protocol::client;

fn main() -> anyhow::Result<()> {
    env_logger::init();
    let arguments: Vec<String> = env::args().skip(1).collect();
    let memory = match arguments.as_slice() {
        [] => None,
        [name, id] if name == "--memory" => Some(
            id.parse::<MemoryId>()
                .context("That is not the ID of a memory")?,
        ),
        _ => anyhow::bail!("Use memory_app, or memory_app --memory <id>"),
    };
    let folder = client::runtime_folder().context(
        "XDG_RUNTIME_DIR is not set, so there is no place to find Mycelium Runtime. Set it, or MYCELIUM_RUNTIME_RUNTIME_DIR",
    )?;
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
            ui_appearance::init(look, window::SIZES, cx);
            window::init(cx);
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            let memories = cx.new(|cx| Memories::new(connection, updates, cx));
            let options = WindowOptions {
                app_id: Some("memory_app".to_owned()),
                window_min_size: Some(size(px(360.), px(400.))),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    let programs = Programs {
                        chats: runtime_client::program("chats_app"),
                        settings: runtime_client::program("runtime_app"),
                        read_mycelium: Rc::new(mycelium::read),
                    };
                    let now = Rc::new(|| Timestamp::now().to_zoned_datetime(TimeZone::UTC));
                    let mut view = MemoriesWindow::new(memories, programs, now, window, cx);
                    if let Some(memory) = memory {
                        view.open_once_known(memory);
                    }

                    view
                })
            })
            .detach_and_log_err(cx);
        });

    Ok(())
}
