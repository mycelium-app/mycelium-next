use std::{env, path::PathBuf, rc::Rc, thread};

use anyhow::Context as _;
use chats_app::window::{self, ChatsWindow};
use gpui_kit::{component::TitleBar, *};
use jiff::ZonedDateTime;
use runtime_protocol::{
    client,
    id::{ChatId, Tag},
};
use ui_chat::{chats::Chats, outbox::Outbox, view::SIZES};

fn main() -> anyhow::Result<()> {
    env_logger::init();
    let arguments: Vec<String> = env::args().skip(1).collect();
    let linked: Option<ChatId> = match arguments.as_slice() {
        [] => None,
        [option, chat] if option == "--chat" => {
            let chat = chat.parse::<ChatId>();
            Some(chat.context("Give the ID of the chat after --chat")?)
        }
        _ => anyhow::bail!("Start chats_app alone, or with --chat and the ID of a chat"),
    };
    let folder = client::runtime_folder().context(
        "XDG_RUNTIME_DIR is not set, so there is no place to find Mycelium Runtime. Set it, or MYCELIUM_RUNTIME_RUNTIME_DIR",
    )?;
    let unsent = data_folder()
        .context("Set HOME, so that there is a place to keep unsent messages")?
        .join("mycelium-chats/unsent")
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
            window::init(cx);
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            let chats =
                cx.new(|cx| Chats::new(connection, updates, outbox, Tag::new(window::TAG), cx));
            let options = WindowOptions {
                app_id: Some("chats_app".to_owned()),
                window_min_size: Some(size(px(360.), px(400.))),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    let settings = runtime_client::program("runtime_app");
                    let now = Rc::new(ZonedDateTime::now);
                    let mut chats = ChatsWindow::new(chats, settings, now, window, cx);
                    if let Some(chat) = linked {
                        chats.open(chat, window, cx);
                    }

                    chats
                })
            })
            .detach_and_log_err(cx);
        });

    if saving.join().is_err() {
        anyhow::bail!("The last unsent messages were not kept");
    }

    Ok(())
}

fn data_folder() -> Option<PathBuf> {
    let chosen = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    chosen
        .filter(|folder| folder.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".local/share")))
}
