#![allow(clippy::unwrap_used)]

mod support;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::{sync::Arc, time::Duration};

use image::RgbImage;
use runtime_client::desktop::{Frame, Served, Update};
use runtime_protocol::{
    desktop::{Command, Input, Request, State},
    id::ChatId,
};
use rustix::fs::{CWD, FileType, Mode, mknodat};
use serde_json::{Value, json};
use support::Folder;
use tokio::{sync::mpsc::UnboundedReceiver, task::spawn_blocking, time::timeout};
use workspaces_protocol::message::{Reply, Request as Ask};
use world::World;

const LARGEST_PICTURE: usize = 750_000;

/// A chat on `atlas`, and the desktops that its agent opens.
struct Office {
    world: World,
    chat: ChatId,
    folder: Folder,
    desktops: UnboundedReceiver<Served>,
}

impl Office {
    fn new() -> Self {
        let world = World::new();
        let folder = Folder::empty();
        let chat = world.add_chat(folder.path());
        let desktops = world.runtime.serve_desktops();
        Self {
            world,
            chat,
            folder,
            desktops,
        }
    }

    /// What a tool answers while `play` is the desktop.
    async fn call(
        &mut self,
        tool: &str,
        arguments: Value,
        play: impl AsyncFnOnce(&mut Served),
    ) -> Result<(String, RgbImage), String> {
        let playing = async {
            let mut served = self.desktops.recv().await.unwrap();
            assert_eq!(served.chat, self.chat);
            play(&mut served).await;
            served.updates.closed().await;
            served
        };
        let output = self.world.output(self.chat, tool, arguments);
        let (output, _) = tokio::join!(output, playing);
        let output = output?;
        let png = output.image.unwrap();
        assert!(png.len() <= LARGEST_PICTURE);
        let picture = image::load_from_memory(&png).unwrap();
        Ok((output.text, picture.into_rgb8()))
    }

    async fn use_desktop(&mut self, actions: Value) -> (Result<String, String>, Vec<Input>) {
        let mut inputs = Vec::new();
        let used = self.call(
            "use_desktop",
            json!({ "actions": actions }),
            async |served| {
                runs(served);
                while let Some(Request::Input(input)) = served.requests.recv().await {
                    inputs.push(input);
                }
            },
        );
        let used = used.await.map(|(text, _)| text);
        (used, inputs)
    }
}

fn says(served: &Served, state: State) {
    let has_control = false;
    let _ = served.updates.send(Update::State { state, has_control });
}

fn shows(served: &Served, width: u16, height: u16, pixels: Vec<u8>) {
    let pixels = Arc::from(pixels);
    served.frames.send_replace(Some(Frame {
        width,
        height,
        pixels,
    }));
}

fn runs(served: &Served) {
    says(served, State::Agent);
    shows(served, 400, 300, [10, 20, 30, 255].repeat(400 * 300));
}

fn pointer(x: u16, y: u16, buttons: u8) -> Input {
    Input::Pointer { x, y, buttons }
}

fn key(keysym: u32, down: bool) -> Input {
    Input::Key { keysym, down }
}

#[tokio::test(start_paused = true)]
async fn an_agent_sees_the_desktop_with_its_size() {
    let mut office = Office::new();
    let look = office.call("look_at_desktop", json!({}), async |served| runs(served));
    let (text, picture) = look.await.unwrap();
    assert_eq!(text, "The desktop is 400 x 300 pixels.");
    assert_eq!(picture.dimensions(), (400, 300));
    assert_eq!(picture.get_pixel(399, 299).0, [10, 20, 30]);
}

#[tokio::test(start_paused = true)]
async fn a_picture_that_is_too_large_shrinks_and_says_by_how_much() {
    let mut office = Office::new();
    let (width, height) = (1600_u16, 1000_u16);
    let mut noise = 1_u32;
    let pixels = std::iter::repeat_with(|| {
        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        noise.to_be_bytes()[0]
    });
    let pixels: Vec<u8> = pixels.take(1600 * 1000 * 4).collect();
    let look = office.call("look_at_desktop", json!({}), async |served| {
        says(served, State::Agent);
        shows(served, width, height, pixels);
    });
    let (text, picture) = look.await.unwrap();
    let factor = f64::from(width) / f64::from(picture.width());
    assert!(factor > 1.0);
    assert!(text.starts_with("The desktop is 1600 x 1000 pixels."));
    assert!(text.contains(&format!("by {factor:.3} ")), "{text}");
}

#[tokio::test(start_paused = true)]
async fn an_agent_uses_the_mouse_and_the_keyboard() {
    let mut office = Office::new();
    let cases = [
        (
            json!([{ "do": "click", "x": 5, "y": 6 }]),
            vec![pointer(5, 6, 0), pointer(5, 6, 1), pointer(5, 6, 0)],
        ),
        (
            json!([{ "do": "click", "x": 5, "y": 6, "button": "right", "times": 2 }]),
            vec![
                pointer(5, 6, 0),
                pointer(5, 6, 4),
                pointer(5, 6, 0),
                pointer(5, 6, 4),
                pointer(5, 6, 0),
            ],
        ),
        (
            json!([
                { "do": "scroll", "x": 1, "y": 2, "down": 1 },
                { "do": "scroll", "x": 1, "y": 2, "down": -1 },
            ]),
            vec![
                pointer(1, 2, 0),
                pointer(1, 2, 16),
                pointer(1, 2, 0),
                pointer(1, 2, 0),
                pointer(1, 2, 8),
                pointer(1, 2, 0),
            ],
        ),
        (
            json!([{ "do": "type", "text": "A€\n" }, { "do": "wait", "seconds": 1 }]),
            vec![
                key(0x41, true),
                key(0x41, false),
                key(0x0100_20ac, true),
                key(0x0100_20ac, false),
                key(0xff0d, true),
                key(0xff0d, false),
            ],
        ),
        (
            json!([{ "do": "key", "keys": "ctrl+shift+t" }]),
            vec![
                key(0xffe3, true),
                key(0xffe1, true),
                key(0x54, true),
                key(0x54, false),
                key(0xffe1, false),
                key(0xffe3, false),
            ],
        ),
    ];
    for (actions, expected) in cases {
        let (used, inputs) = office.use_desktop(actions).await;
        used.unwrap();
        assert_eq!(inputs, expected);
    }

    let drag = json!([{ "do": "drag", "x": 10, "y": 200, "to_x": 110, "to_y": 100 }]);
    let (_, inputs) = office.use_desktop(drag).await;
    assert_eq!(inputs[..2], [pointer(10, 200, 0), pointer(10, 200, 1)]);
    assert!(inputs.contains(&pointer(60, 150, 1)));
    let end = [pointer(110, 100, 1), pointer(110, 100, 0)];
    assert!(inputs.ends_with(&end));
}

#[tokio::test(start_paused = true)]
async fn nothing_happens_if_one_action_is_wrong() {
    let mut office = Office::new();
    let click = json!({ "do": "click", "x": 5, "y": 6 });
    let cases = [
        (json!({ "do": "move", "x": 400, "y": 6 }), "outside"),
        (json!({ "do": "key", "keys": "ctrl+nothing" }), "no key"),
        (json!({ "do": "wait", "seconds": 11 }), "10 seconds"),
        (json!({ "do": "type", "text": "\u{7}" }), "no key types"),
        (
            json!({ "do": "key", "keys": "a+b+c+d+e+f+g+h+i" }),
            "8 keys",
        ),
    ];
    for (wrong, expected) in cases {
        let (used, inputs) = office.use_desktop(json!([click, wrong])).await;
        let problem = used.unwrap_err();
        assert!(problem.contains(expected), "{problem}");
        assert!(inputs.is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn an_agent_stops_when_a_person_takes_over() {
    let mut office = Office::new();
    let taken = office.call("look_at_desktop", json!({}), async |served| {
        runs(served);
        says(served, State::TakenOver);
    });
    let problem = taken.await.unwrap_err();
    assert!(problem.starts_with("A person took over"), "{problem}");

    let actions = json!([
        { "do": "move", "x": 1, "y": 1 },
        { "do": "wait", "seconds": 5 },
        { "do": "move", "x": 2, "y": 2 },
    ]);
    let mut inputs = Vec::new();
    let used = office.call(
        "use_desktop",
        json!({ "actions": actions }),
        async |served| {
            runs(served);
            while let Some(Request::Input(input)) = served.requests.recv().await {
                inputs.push(input);
                says(served, State::TakenOver);
            }
        },
    );
    let problem = used.await.unwrap_err();
    assert!(problem.starts_with("A person took over"), "{problem}");
    assert_eq!(inputs, [pointer(1, 1, 0)]);
}

#[tokio::test(start_paused = true)]
async fn an_agent_stops_also_if_the_person_hands_the_desktop_back_at_once() {
    let mut office = Office::new();
    let actions = json!([
        { "do": "move", "x": 1, "y": 1 },
        { "do": "wait", "seconds": 5 },
        { "do": "move", "x": 2, "y": 2 },
    ]);
    let mut inputs = Vec::new();
    let used = office.call(
        "use_desktop",
        json!({ "actions": actions }),
        async |served| {
            runs(served);
            while let Some(Request::Input(input)) = served.requests.recv().await {
                inputs.push(input);
                says(served, State::TakenOver);
                says(served, State::Idle);
            }
        },
    );
    let problem = used.await.unwrap_err();
    assert!(problem.starts_with("A person took over"), "{problem}");
    assert_eq!(inputs, [pointer(1, 1, 0)]);
}

#[tokio::test(start_paused = true)]
async fn actions_that_take_too_long_together_do_not_start() {
    let mut office = Office::new();
    let scroll = json!({ "do": "scroll", "x": 1, "y": 2, "down": 100 });
    let (used, inputs) = office.use_desktop(json!(vec![scroll; 7])).await;
    let problem = used.unwrap_err();
    assert!(problem.contains("25 seconds"), "{problem}");
    assert!(inputs.is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_agent_learns_why_there_is_no_desktop() {
    let mut office = Office::new();
    let cases = [
        (State::None, "open_on_desktop"),
        (State::Off, "VNC"),
        (State::Missing(vec!["wayvnc".to_owned()]), "needs wayvnc"),
    ];
    for (state, expected) in cases {
        let look = office.call("look_at_desktop", json!({}), async |served| {
            says(served, state);
        });
        let problem = look.await.unwrap_err();
        assert!(problem.contains(expected), "{problem}");
    }
}

async fn starts(served: &mut Served) {
    says(served, State::None);
    let start = Request::Command(Command::Start);
    assert_eq!(served.requests.recv().await, Some(start));
    says(served, State::Starting);
    runs(served);
}

#[tokio::test]
async fn opening_a_program_starts_the_desktop_first() {
    let mut office = Office::new();
    let command = json!({ "command": ["touch", "opened"] });
    let opened = office.call("open_on_desktop", command, starts).await;
    opened.unwrap();
    assert!(office.folder.path().join("opened").exists());
}

#[tokio::test]
async fn a_desktop_that_failed_before_can_be_started_again() {
    let mut office = Office::new();
    let command = json!({ "command": ["touch", "opened"] });
    let opened = office.call("open_on_desktop", command, async |served| {
        says(served, State::Stopped);
        let before = "The desktop stopped: no graphics".to_owned();
        let _ = served.updates.send(Update::Error(before));
        served.requests.recv().await.unwrap();
        says(served, State::Starting);
        runs(served);
    });
    opened.await.unwrap();
    assert!(office.folder.path().join("opened").exists());
}

#[tokio::test]
async fn a_program_that_fails_says_why() {
    let mut office = Office::new();
    let command = json!({ "command": ["sh", "-c", "echo no display >&2; exit 1"] });
    let opened = office.call("open_on_desktop", command, async |served| runs(served));
    let problem = opened.await.unwrap_err();
    assert_eq!(problem, "The program did not start: no display");
}

#[tokio::test]
async fn a_program_never_shows_on_the_desktop_of_the_person() {
    let Office {
        world,
        chat,
        folder,
        mut desktops,
    } = Office::new();
    let command = json!({ "command": ["touch", "opened"] });
    let opened = world.output(chat, "open_on_desktop", command);
    let playing = async {
        let served = desktops.recv().await.unwrap();
        drop(desktops);
        runs(&served);
        served.updates.closed().await;
    };
    let (opened, ()) = tokio::join!(opened, playing);
    let problem = opened.unwrap_err();
    assert_eq!(problem, "The desktop closed. Try again");
    assert!(!folder.path().join("opened").exists());
}

#[tokio::test]
async fn a_program_finds_only_the_desktop_of_its_chat() {
    let mut office = Office::new();
    let script = r#"echo "$WAYLAND_DISPLAY $DISPLAY $DBUS_SESSION_BUS_ADDRESS" >&2; exit 1"#;
    let command = json!({ "command": ["sh", "-c", script] });
    let opened = office.call("open_on_desktop", command, async |served| runs(served));
    let problem = opened.await.unwrap_err();
    let expected = format!("/run/{}.wl  disabled:", office.chat);
    assert_eq!(problem, format!("The program did not start: {expected}"));
}

#[tokio::test]
async fn all_that_a_program_started_ends_when_the_limits_of_the_chat_change() {
    let mut office = Office::new();
    let alive = office.folder.path().join("alive");
    mknodat(CWD, &alive, FileType::Fifo, Mode::RWXU, 0).unwrap();
    let ends = spawn_blocking(move || std::fs::read(alive).unwrap());
    let script = "(echo started; exec sleep 60) > alive & wait";
    let command = json!({ "command": ["sh", "-c", script] });
    let opened = office.call("open_on_desktop", command, async |served| runs(served));
    opened.await.unwrap();
    assert!(!ends.is_finished());
    office.world.change_limits(office.chat);
    let said = timeout(Duration::from_secs(20), ends).await.unwrap();
    assert_eq!(said.unwrap(), b"started\n");
}

#[tokio::test(start_paused = true)]
async fn a_desktop_that_does_not_start_says_why() {
    let mut office = Office::new();
    let command = json!({ "command": ["touch", "opened"] });
    let opened = office.call("open_on_desktop", command, async |served| {
        says(served, State::None);
        served.requests.recv().await.unwrap();
        says(served, State::Starting);
        says(served, State::Stopped);
        let problem = "The desktop did not start: no graphics".to_owned();
        let _ = served.updates.send(Update::Error(problem));
    });
    let problem = opened.await.unwrap_err();
    assert_eq!(problem, "The desktop did not start: no graphics");
    assert!(!office.folder.path().join("opened").exists());
}

#[tokio::test(start_paused = true)]
async fn a_window_cannot_open_a_program() {
    let office = Office::new();
    let world = &office.world;
    let mut window = world.window().await;
    let run = Ask::RunOnDesktop {
        chat: office.chat,
        command: vec!["touch".to_owned(), "opened".to_owned()],
    };
    let answer: Result<Reply, String> = window.ask(run).await;
    answer.unwrap_err();
    assert!(!office.folder.path().join("opened").exists());
}
