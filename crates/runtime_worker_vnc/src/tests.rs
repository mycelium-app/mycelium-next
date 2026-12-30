#![allow(clippy::unwrap_used)]

use runtime_protocol::id::MachineId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

fn worker(
    enabled: bool,
    probe: impl Fn() -> Vec<String> + Send + 'static,
) -> (Desktop, mpsc::UnboundedReceiver<UnixStream>) {
    let (connections, servers) = mpsc::unbounded_channel();
    let desktop = Desktop::with_probe(
        ChatId::generate(),
        enabled,
        move || {
            let (socket, server) = UnixStream::pair().unwrap();
            connections.send(server).unwrap();

            async move { Ok((socket, ())) }
        },
        probe,
    );

    (desktop, servers)
}

const UPDATE: [u8; 20] = [0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 3, 6, 9, 0];

async fn picture(servers: &mut mpsc::UnboundedReceiver<UnixStream>) -> UnixStream {
    let mut server = servers.recv().await.unwrap();
    server.write_all(b"RFB 003.008\n").await.unwrap();
    let mut version = [0; 12];
    server.read_exact(&mut version).await.unwrap();
    assert_eq!(&version, b"RFB 003.008\n");
    server.write_all(&[1, 1]).await.unwrap();
    assert_eq!(server.read_u8().await.unwrap(), 1);
    server.write_u32(0).await.unwrap();
    assert_eq!(server.read_u8().await.unwrap(), 1);
    server.write_u16(1).await.unwrap();
    server.write_u16(1).await.unwrap();
    server.write_all(&[0; 20]).await.unwrap();
    let mut config = [0; 38];
    server.read_exact(&mut config).await.unwrap();
    assert_eq!(&config[28..], &[3, 0, 0, 0, 0, 0, 0, 1, 0, 1]);
    server.write_all(&UPDATE).await.unwrap();

    server
}

async fn next_input(server: &mut UnixStream) -> Vec<u8> {
    loop {
        let kind = server.read_u8().await.unwrap();
        let length = match kind {
            3 => 9,
            4 => 7,
            5 => 5,
            _ => panic!("Unexpected message {kind}"),
        };
        let mut message = vec![kind; length + 1];
        server.read_exact(&mut message[1..]).await.unwrap();

        if kind != 3 {
            return message;
        }
    }
}

fn key(keysym: u32) -> Input {
    Input::Key { keysym, down: true }
}

fn key_message(keysym: u8, down: bool) -> [u8; 8] {
    [4, u8::from(down), 0, 0, 0, 0, 0, keysym]
}

async fn reached(session: &Session, expected: State) {
    let mut states = session.watch();
    tokio::time::timeout(
        Duration::from_secs(30),
        states.wait_for(|state| *state == expected),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn takeover_releases_keys_and_only_the_owner_can_send_input_until_it_disconnects() {
    let (desktop, mut servers) = worker(true, Vec::new);
    let agent = desktop
        .connect(OpenedBy::Server(MachineId::new("atlas")))
        .unwrap();
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    let other = desktop.connect(OpenedBy::Window(None)).unwrap();
    agent.command(Command::Start).await.unwrap();
    reached(&window, State::Starting).await;
    let mut server = picture(&mut servers).await;
    reached(&window, State::Agent).await;
    let frames = window.frames();
    assert_eq!(&*frames.borrow().as_ref().unwrap().pixels, &[3, 6, 9, 255]);
    assert!(agent.command(Command::TakeOver).await.is_err());
    assert!(window.input(key(65)).await.is_err());
    agent.input(key(65)).await.unwrap();
    window.command(Command::TakeOver).await.unwrap();
    reached(&agent, State::TakenOver).await;
    assert!(window.has_control());
    assert!(!other.has_control());
    assert!(other.command(Command::TakeOver).await.is_err());
    assert!(other.command(Command::HandBack).await.is_err());
    assert!(other.input(key(65)).await.is_err());
    assert!(agent.input(key(65)).await.is_err());
    window
        .input(Input::Pointer {
            x: 0,
            y: 0,
            buttons: 1,
        })
        .await
        .unwrap();
    drop(window);
    reached(&agent, State::Agent).await;
    agent.input(key(65)).await.unwrap();
    other.command(Command::TakeOver).await.unwrap();
    other.input(key(66)).await.unwrap();
    other.command(Command::HandBack).await.unwrap();
    agent.input(key(65)).await.unwrap();

    for expected in [
        key_message(65, true).as_slice(),
        &key_message(65, false),
        &[5, 1, 0, 0, 0, 0],
        &[5, 0, 0, 0, 0, 0],
        &key_message(65, true),
        &key_message(65, false),
        &key_message(66, true),
        &key_message(66, false),
        &key_message(65, true),
    ] {
        assert_eq!(next_input(&mut server).await, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn an_agent_session_that_ends_releases_only_the_keys_it_held() {
    let (desktop, mut servers) = worker(true, Vec::new);
    let connect = || {
        desktop
            .connect(OpenedBy::Server(MachineId::new("atlas")))
            .unwrap()
    };
    let leaving = connect();
    let staying = connect();
    staying.command(Command::Start).await.unwrap();
    let mut server = picture(&mut servers).await;
    reached(&staying, State::Agent).await;
    leaving.input(key(65)).await.unwrap();
    staying.input(key(66)).await.unwrap();
    drop(leaving);
    staying.input(key(67)).await.unwrap();

    for expected in [
        key_message(65, true),
        key_message(66, true),
        key_message(65, false),
        key_message(67, true),
    ] {
        assert_eq!(next_input(&mut server).await, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn a_window_can_end_a_desktop_in_use_unless_another_window_controls_it() {
    let (desktop, mut servers) = worker(true, Vec::new);
    let agent = desktop
        .connect(OpenedBy::Server(MachineId::new("atlas")))
        .unwrap();
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    let other = desktop.connect(OpenedBy::Window(None)).unwrap();
    agent.command(Command::Start).await.unwrap();
    let _silent = servers.recv().await.unwrap();
    window.command(Command::Stop).await.unwrap();
    reached(&window, State::None).await;
    agent.command(Command::Start).await.unwrap();
    let _first = picture(&mut servers).await;
    reached(&window, State::Agent).await;
    assert!(agent.command(Command::Restart).await.is_err());
    assert!(agent.command(Command::Stop).await.is_err());
    window.command(Command::Restart).await.unwrap();
    let _second = picture(&mut servers).await;
    reached(&window, State::Agent).await;
    window.command(Command::TakeOver).await.unwrap();
    assert!(agent.command(Command::HandBack).await.is_err());
    assert!(other.command(Command::Restart).await.is_err());
    assert!(other.command(Command::Stop).await.is_err());
    window.command(Command::Stop).await.unwrap();
    reached(&agent, State::None).await;
    assert!(!window.has_control());
}

#[tokio::test(start_paused = true)]
async fn a_chat_survives_viewer_loss_but_not_restart_stop_or_disable() {
    let (desktop, mut servers) = worker(true, Vec::new);
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    window.command(Command::Start).await.unwrap();
    let mut first = picture(&mut servers).await;
    reached(&window, State::Idle).await;
    drop(window);
    let next = desktop.connect(OpenedBy::Window(None)).unwrap();
    assert!(next.frames().borrow().is_some());
    next.command(Command::Restart).await.unwrap();
    let mut bytes = Vec::new();
    let _ = first.read_to_end(&mut bytes).await;
    let _second = picture(&mut servers).await;
    reached(&next, State::Idle).await;
    next.command(Command::Stop).await.unwrap();
    reached(&next, State::None).await;
    assert!(next.frames().borrow().is_none());
    next.command(Command::Start).await.unwrap();
    let _third = picture(&mut servers).await;
    reached(&next, State::Idle).await;
    next.command(Command::TakeOver).await.unwrap();
    desktop.set_enabled(false);
    reached(&next, State::Off).await;
    assert!(!next.has_control());
    assert!(next.frames().borrow().is_none());
}

#[tokio::test(start_paused = true)]
async fn off_and_missing_programs_prevent_launch_until_rechecked() {
    let missing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let installed = missing.clone();
    let (desktop, mut servers) = worker(false, move || {
        if installed.load(Ordering::Relaxed) {
            vec!["wayvnc".to_owned()]
        } else {
            vec![]
        }
    });
    assert!(desktop.connect(OpenedBy::Mcp).is_err());
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    assert!(window.command(Command::Start).await.is_err());
    desktop.set_enabled(true);
    reached(&window, State::Missing(vec!["wayvnc".to_owned()])).await;
    assert!(window.command(Command::Start).await.is_err());
    assert!(servers.try_recv().is_err());
    let agent = desktop
        .connect(OpenedBy::Server(MachineId::new("atlas")))
        .unwrap();
    missing.store(false, Ordering::Relaxed);
    assert!(agent.command(Command::CheckAgain).await.is_err());
    window.command(Command::CheckAgain).await.unwrap();
    reached(&window, State::None).await;
}

#[tokio::test(start_paused = true)]
async fn stalled_or_lost_desktop_releases_takeover_and_can_start_again() {
    let (desktop, mut servers) = worker(true, Vec::new);
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    window.command(Command::Start).await.unwrap();
    let _silent = servers.recv().await.unwrap();
    reached(&window, State::Stopped).await;
    window.command(Command::Start).await.unwrap();
    let server = picture(&mut servers).await;
    reached(&window, State::Idle).await;
    window.command(Command::TakeOver).await.unwrap();
    drop(server);
    reached(&window, State::Stopped).await;
    assert!(!window.has_control());
    window.command(Command::Start).await.unwrap();
    let _stalled = picture(&mut servers).await;
    reached(&window, State::Idle).await;
    reached(&window, State::Stopped).await;
    window.command(Command::Start).await.unwrap();
    let mut partial = picture(&mut servers).await;
    reached(&window, State::Idle).await;
    partial.write_all(&UPDATE[..18]).await.unwrap();
    reached(&window, State::Stopped).await;
}

#[tokio::test(start_paused = true)]
async fn an_unsupported_display_server_is_refused_at_once_with_the_reason() {
    let greeting = b"RFB 003.008\n";
    let oversized = [greeting.as_slice(), &[1, 1, 0, 0, 0, 0, 255, 255, 255, 255]].concat();

    for (opening, reason) in [
        (
            b"RFB 003.003\n".to_vec(),
            "its screen uses an unsupported version of VNC",
        ),
        (
            [greeting.as_slice(), &[1, 2]].concat(),
            "its screen asks for a sign-in",
        ),
        (
            oversized,
            "its screen size of 65535 by 65535 is not supported",
        ),
    ] {
        let (desktop, mut servers) = worker(true, Vec::new);
        let window = desktop.connect(OpenedBy::Window(None)).unwrap();
        window.command(Command::Start).await.unwrap();
        let started = Instant::now();
        let mut server = servers.recv().await.unwrap();
        server.write_all(&opening).await.unwrap();
        reached(&window, State::Stopped).await;
        assert!(started.elapsed() < Duration::from_secs(1));
        let problem = desktop.problem().borrow().clone();
        assert_eq!(
            problem.unwrap(),
            format!("The desktop did not start: {reason}")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_reason_a_desktop_ended_lasts_until_it_is_started_again() {
    let (desktop, mut servers) = worker(true, Vec::new);
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    let problem = || desktop.problem().borrow().clone();
    window.command(Command::Start).await.unwrap();
    drop(servers.recv().await.unwrap());
    reached(&window, State::Stopped).await;
    assert_eq!(
        problem().unwrap(),
        "The desktop did not start: its screen closed the connection"
    );
    window.command(Command::Start).await.unwrap();
    assert_eq!(problem(), None);
    let _silent = servers.recv().await.unwrap();
    reached(&window, State::Stopped).await;
    assert_eq!(
        problem().unwrap(),
        "The desktop did not start: it took over 20 seconds"
    );
    window.command(Command::Start).await.unwrap();
    let server = picture(&mut servers).await;
    reached(&window, State::Idle).await;
    drop(server);
    reached(&window, State::Stopped).await;
    assert_eq!(
        problem().unwrap(),
        "The desktop stopped: its screen closed the connection"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_launch_gives_its_reason() {
    let desktop = Desktop::with_probe(
        ChatId::generate(),
        true,
        || async { Err::<(UnixStream, ()), _>(io::Error::other("bubblewrap is missing")) },
        Vec::new,
    );
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    window.command(Command::Start).await.unwrap();
    reached(&window, State::Stopped).await;
    let problem = desktop.problem().borrow().clone();
    assert_eq!(
        problem.unwrap(),
        "The desktop did not start: bubblewrap is missing"
    );
}

#[tokio::test(start_paused = true)]
async fn copying_a_large_text_keeps_the_desktop_running() {
    let (desktop, mut servers) = worker(true, Vec::new);
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    window.command(Command::Start).await.unwrap();
    let mut server = picture(&mut servers).await;
    reached(&window, State::Idle).await;
    let mut frames = window.frames();
    frames.mark_unchanged();
    let text = vec![b'a'; 2 * 1024 * 1024];
    server.write_all(&[3, 0, 0, 0]).await.unwrap();
    server.write_u32(text.len() as u32).await.unwrap();
    server.write_all(&text).await.unwrap();
    server.write_all(&UPDATE).await.unwrap();
    frames.changed().await.unwrap();
    assert!(frames.borrow().is_some());
    assert_eq!(*window.watch().borrow(), State::Idle);
}

#[tokio::test(start_paused = true)]
async fn frames_stay_limited_to_twenty_a_second_after_an_idle_minute() {
    let (desktop, mut servers) = worker(true, Vec::new);
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    window.command(Command::Start).await.unwrap();
    let mut server = picture(&mut servers).await;
    let started = Instant::now();
    let mut request = [0; 10];

    while started.elapsed() < Duration::from_secs(60) {
        server.read_exact(&mut request).await.unwrap();

        if request[1] == 0 {
            server.write_all(&UPDATE).await.unwrap();
        }
    }

    let busy = Instant::now();

    for _ in 0..21 {
        server.write_all(&UPDATE).await.unwrap();
        server.read_exact(&mut request).await.unwrap();
    }

    assert!(busy.elapsed() >= Duration::from_millis(900));
}

#[tokio::test(start_paused = true)]
async fn removing_a_chat_ends_its_session_even_with_a_window_still_open() {
    let (desktop, mut servers) = worker(true, Vec::new);
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    window.command(Command::Start).await.unwrap();
    let _server = picture(&mut servers).await;
    reached(&window, State::Idle).await;
    window.command(Command::TakeOver).await.unwrap();
    drop(desktop);
    reached(&window, State::None).await;
    assert!(!window.has_control());
    assert!(window.frames().borrow().is_none());
    assert!(window.command(Command::Start).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_rectangle_outside_the_desktop_ends_the_session() {
    let (desktop, mut servers) = worker(true, Vec::new);
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    window.command(Command::Start).await.unwrap();
    let mut server = picture(&mut servers).await;
    reached(&window, State::Idle).await;
    server
        .write_all(&[0, 0, 0, 1, 0, 1, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0])
        .await
        .unwrap();
    reached(&window, State::Stopped).await;
    assert!(window.frames().borrow().is_none());
}

#[test]
fn probe_returns_launch_paths_and_only_names_missing_executables() {
    use std::os::unix::fs::symlink;

    let folder = tempfile::tempdir().unwrap();
    let search = || Programs::in_path(&[PathBuf::from("."), folder.path().to_owned()]);
    let sway = folder.path().join("sway");
    let wayvnc = folder.path().join("wayvnc");
    symlink(std::env::current_exe().unwrap(), &sway).unwrap();
    std::fs::write(&wayvnc, b"").unwrap();
    assert_eq!(search().unwrap_err(), ["wayvnc"]);
    std::fs::set_permissions(&wayvnc, std::fs::Permissions::from_mode(0o755)).unwrap();
    let programs = search().unwrap();
    assert_eq!(programs.sway, sway);
    assert_eq!(programs.wayvnc, wayvnc);

    let earlier = tempfile::tempdir().unwrap();
    let first = earlier.path().join("sway");
    symlink(std::env::current_exe().unwrap(), &first).unwrap();
    let both = [earlier.path().to_owned(), folder.path().to_owned()];
    let programs = Programs::in_path(&both).unwrap();
    assert_eq!((programs.sway, programs.wayvnc), (first, wayvnc));
}

#[tokio::test(start_paused = true)]
async fn dropping_a_desktop_cancels_a_pending_launch_and_invalidates_every_viewer() {
    let (started, mut launches) = mpsc::unbounded_channel();
    let desktop = Desktop::with_probe(
        ChatId::generate(),
        true,
        move || {
            let started = started.clone();

            async move {
                let (guard, cancelled) = oneshot::channel::<()>();
                started.send(cancelled).unwrap();
                let socket = std::future::pending::<UnixStream>().await;

                Ok((socket, guard))
            }
        },
        Vec::new,
    );
    let agent = desktop
        .connect(OpenedBy::Server(MachineId::new("atlas")))
        .unwrap();
    let window = desktop.connect(OpenedBy::Window(None)).unwrap();
    let mut states = window.watch();
    let mut frames = agent.frames();
    agent.command(Command::Start).await.unwrap();
    let cancelled = launches.recv().await.unwrap();
    drop(desktop);
    assert!(agent.command(Command::Start).await.is_err());
    assert!(window.command(Command::TakeOver).await.is_err());
    assert!(
        tokio::time::timeout(Duration::from_secs(1), cancelled)
            .await
            .unwrap()
            .is_err()
    );
    assert!(states.wait_for(|_| false).await.is_err());
    assert!(frames.wait_for(|_| false).await.is_err());
}
