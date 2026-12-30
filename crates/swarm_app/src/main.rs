use std::{env, path::PathBuf, rc::Rc, thread};

use anyhow::Context as _;
use gpui_kit::{component::TitleBar, *};
use jiff::ZonedDateTime;
use runtime_client::{arguments, instance};
use runtime_protocol::{
    client,
    id::{Tag, Timestamp},
};
use swarm_app::{swarm::Swarm, window::SwarmWindow};
use ui_chat::{chats::Chats, later_starts, outbox::Outbox, view::SIZES};

fn main() -> anyhow::Result<()> {
    env_logger::init();
    let arguments: Vec<String> = env::args().skip(1).collect();
    let linked = arguments::chat("swarm_app", &arguments)?;
    let folder = client::runtime_folder().context(
        "XDG_RUNTIME_DIR is not set, so there is no place to find Mycelium Runtime. Set it, or MYCELIUM_RUNTIME_RUNTIME_DIR",
    )?;
    let Some(instance) = instance::open(&folder, "swarm", &arguments) else {
        return Ok(());
    };
    let unsent = data_folder()
        .context("Set HOME, so that there is a place to keep unsent messages")?
        .join("mycelium-swarm/unsent")
        .join(folder.to_string_lossy().replace('/', "-"));
    let (outbox, saving) = Outbox::open(unsent.clone())
        .with_context(|| format!("Unsent messages cannot be kept in {}", unsent.display()))?;
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let saving = thread::Builder::new()
        .name("unsent messages".to_owned())
        .spawn(move || runtime.block_on(saving))?;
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
            ui_appearance::init(look, SIZES, cx);
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            let tag = Tag::new(swarm_protocol::TAG);
            let chats = cx.new(|cx| Chats::new(connection, updates, outbox, tag, cx));
            let of_chats = chats.clone();
            let swarm = cx.new(|cx| Swarm::new(of_chats, Rc::new(now), cx));
            let options = WindowOptions {
                app_id: Some("swarm_app".to_owned()),
                window_min_size: Some(size(px(360.), px(400.))),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    let settings = runtime_client::program("runtime_app");
                    let clock = Rc::new(ZonedDateTime::now);
                    let mut window_app =
                        SwarmWindow::new(chats, swarm, settings, clock, window, cx);
                    if let Some(chat) = linked {
                        window_app.open(chat, window, cx);
                    }

                    later_starts::follow("swarm_app", instance, SwarmWindow::open, window, cx);

                    window_app
                })
            })
            .detach_and_log_err(cx);
        });

    if saving.join().is_err() {
        anyhow::bail!("The last unsent messages were not kept");
    }

    Ok(())
}

fn now() -> Timestamp {
    let now = jiff::Timestamp::now().as_millisecond();
    Timestamp(u64::try_from(now).unwrap_or_default())
}

fn data_folder() -> Option<PathBuf> {
    let chosen = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    chosen
        .filter(|folder| folder.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".local/share")))
}
