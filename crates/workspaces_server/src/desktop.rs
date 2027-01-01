//! What the agent of a chat does at the chat's desktop.

use std::{io::Cursor, path::Path, process::Stdio, time::Duration};

use image::{
    DynamicImage, ImageFormat, RgbImage, RgbaImage,
    imageops::{self, FilterType},
};
use runtime_client::{
    app::ToolOutput,
    desktop::{Desktop, Frame, Update},
};
use runtime_protocol::{
    app::Terminal,
    desktop::{Command, Input, Request, State},
    id::ChatId,
};
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process,
    sync::{mpsc::error::TryRecvError, oneshot},
    task::spawn_blocking,
    time::{Instant, sleep, timeout},
};
use workspaces_protocol::{
    keysyms::{ALT, CONTROL, SHIFT, SUPER, of_character, of_name},
    message,
};

use crate::{problem::Problem, server::Server};

pub const MOST_ACTIONS: usize = 50;
pub const LONGEST_WAIT: u64 = 10;
pub const LONGEST_TEXT: usize = 2_000;
/// Agents give up on a tool that takes much longer.
const LONGEST_USE: Duration = Duration::from_secs(25);
const MOST_KEYS: usize = 8;

/// Longer than Runtime gives a desktop to start.
const STARTS_WITHIN: Duration = Duration::from_secs(25);
const SHOWS_WITHIN: Duration = Duration::from_secs(5);
/// The reason follows right after the state.
const REASON_WITHIN: Duration = Duration::from_secs(1);
/// A program that fails later than this counts as started.
const FAILS_WITHIN: Duration = Duration::from_secs(2);
/// A picture is taken once nothing moved for this long.
const STILL_FOR: Duration = Duration::from_millis(300);
const SETTLES_WITHIN: Duration = Duration::from_secs(2);
const AFTER_POINTER: Duration = Duration::from_millis(20);
const AFTER_KEY: Duration = Duration::from_millis(4);

/// As base64, it leaves room for the rest of a message to Runtime.
const LARGEST_PICTURE: usize = 750_000;
const LARGEST_ERROR: usize = 2_000;
const STEPS_OF_A_DRAG: i32 = 10;

const LEFT: u8 = 1;
const MIDDLE: u8 = 2;
const RIGHT: u8 = 4;
const WHEEL_UP: u8 = 8;
const WHEEL_DOWN: u8 = 16;

#[derive(Deserialize)]
pub struct OpenProgram {
    command: Vec<String>,
}

#[derive(Deserialize)]
pub struct UseDesktop {
    actions: Vec<Action>,
}

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Move {
        x: u16,
        y: u16,
    },
    Click {
        x: u16,
        y: u16,
        #[serde(default)]
        button: Button,
        #[serde(default = "once")]
        times: u8,
    },
    Drag {
        x: u16,
        y: u16,
        to_x: u16,
        to_y: u16,
    },
    Scroll {
        x: u16,
        y: u16,
        /// Turns of the wheel, and up if it is negative.
        down: i8,
    },
    Type {
        text: String,
    },
    Key {
        keys: String,
    },
    Wait {
        seconds: u64,
    },
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Button {
    #[default]
    Left,
    Middle,
    Right,
}

fn once() -> u8 {
    1
}

/// Starts the desktop if it does not run, and a program on it.
pub async fn open_program(
    server: &Server,
    chat: ChatId,
    open: OpenProgram,
) -> Result<ToolOutput, Problem> {
    let command = open.command;
    if command.first().is_none_or(String::is_empty) {
        return Err(Problem::other("Give the program to open"));
    }

    let summary = server.chat(chat).ok_or(Problem::Gone)?;
    let mut screen = Screen::open(server, chat).await?;
    screen.start().await?;
    if server.is_here(&summary) {
        server.run_on_desktop(chat, command).await?;
    } else {
        let machine = summary.machine.ok_or(Problem::NoFolder)?;
        let request = message::Request::RunOnDesktop { chat, command };
        server.ask_machine(machine, request, None).await?;
    }

    screen.settle().await;
    screen.picture().await
}

pub async fn look(server: &Server, chat: ChatId) -> Result<ToolOutput, Problem> {
    let mut screen = Screen::open(server, chat).await?;
    screen.picture().await
}

pub async fn use_desktop(
    server: &Server,
    chat: ChatId,
    used: UseDesktop,
) -> Result<ToolOutput, Problem> {
    let actions = used.actions;
    if actions.is_empty() || actions.len() > MOST_ACTIONS {
        return Err(Problem::other("Give 1 to 50 actions"));
    }

    let mut screen = Screen::open(server, chat).await?;
    let frame = screen.frame().await?;
    let steps = plan(&actions, (frame.width, frame.height))?;
    for step in steps {
        screen.catch_up()?;
        if let Some(input) = step.input {
            screen.ask(Request::Input(input))?;
        }

        sleep(step.then_wait).await;
    }

    screen.settle().await;
    screen.picture().await
}

struct Step {
    input: Option<Input>,
    then_wait: Duration,
}

/// Every input of the actions, or what is wrong with one of them.
fn plan(actions: &[Action], (width, height): (u16, u16)) -> Result<Vec<Step>, Problem> {
    let mut steps = Vec::new();
    let (mut waits, mut letters) = (0_u64, 0);
    let on_screen = |x: u16, y: u16| {
        if x < width && y < height {
            return Ok(());
        }

        Err(Problem::other(format!(
            "The position {x}, {y} is outside the desktop, which is {width} x {height} pixels"
        )))
    };
    let point = |x: u16, y: u16, buttons: u8| Step {
        input: Some(Input::Pointer { x, y, buttons }),
        then_wait: AFTER_POINTER,
    };
    let press = |keysym: u32, down: bool| Step {
        input: Some(Input::Key { keysym, down }),
        then_wait: AFTER_KEY,
    };
    for action in actions {
        match action {
            Action::Move { x, y } => {
                on_screen(*x, *y)?;
                steps.push(point(*x, *y, 0));
            }
            Action::Click {
                x,
                y,
                button,
                times,
            } => {
                on_screen(*x, *y)?;
                if !(1..=3).contains(times) {
                    return Err(Problem::other("Click 1 to 3 times"));
                }

                let button = match button {
                    Button::Left => LEFT,
                    Button::Middle => MIDDLE,
                    Button::Right => RIGHT,
                };
                steps.push(point(*x, *y, 0));
                for _ in 0..*times {
                    steps.extend([point(*x, *y, button), point(*x, *y, 0)]);
                }
            }
            Action::Drag { x, y, to_x, to_y } => {
                on_screen(*x, *y)?;
                on_screen(*to_x, *to_y)?;
                steps.extend([point(*x, *y, 0), point(*x, *y, LEFT)]);
                for step in 1..=STEPS_OF_A_DRAG {
                    let (x, y) = (between(*x, *to_x, step), between(*y, *to_y, step));
                    steps.push(point(x, y, LEFT));
                }

                steps.push(point(*to_x, *to_y, 0));
            }
            Action::Scroll { x, y, down } => {
                on_screen(*x, *y)?;
                let wheel = if *down < 0 { WHEEL_UP } else { WHEEL_DOWN };
                steps.push(point(*x, *y, 0));
                for _ in 0..down.unsigned_abs() {
                    steps.extend([point(*x, *y, wheel), point(*x, *y, 0)]);
                }
            }
            Action::Type { text } => {
                for letter in text.chars().filter(|letter| *letter != '\r') {
                    letters += 1;
                    let keysym = match letter {
                        '\n' => of_name("enter"),
                        '\t' => of_name("tab"),
                        letter if letter.is_control() => None,
                        letter => Some(of_character(letter)),
                    };
                    let keysym = keysym.ok_or_else(|| {
                        Problem::other("The text has a character that no key types")
                    })?;
                    steps.extend([press(keysym, true), press(keysym, false)]);
                }
            }
            Action::Key { keys } => {
                let keys = keys_of(keys)?;
                steps.extend(keys.iter().map(|key| press(*key, true)));
                steps.extend(keys.iter().rev().map(|key| press(*key, false)));
            }
            Action::Wait { seconds } => {
                waits = waits.saturating_add(*seconds);
                steps.push(Step {
                    input: None,
                    then_wait: Duration::from_secs(*seconds),
                });
            }
        }
    }

    if waits > LONGEST_WAIT {
        return Err(Problem::other("Wait 10 seconds at most in one call"));
    }

    if letters > LONGEST_TEXT {
        return Err(Problem::other("Type 2,000 characters at most in one call"));
    }

    let takes: Duration = steps.iter().map(|step| step.then_wait).sum();
    if takes > LONGEST_USE {
        return Err(Problem::other(
            "These actions take longer than 25 seconds. Split them over several calls",
        ));
    }

    Ok(steps)
}

fn between(from: u16, to: u16, step: i32) -> u16 {
    let (from, to) = (i32::from(from), i32::from(to));
    let at = from + (to - from) * step / STEPS_OF_A_DRAG;
    u16::try_from(at).unwrap_or_default()
}

/// The keys of a combination such as `ctrl+shift+t`, in the order to press them.
fn keys_of(combination: &str) -> Result<Vec<u32>, Problem> {
    let names: Vec<&str> = combination.split('+').map(str::trim).collect();
    if names.len() > MOST_KEYS {
        return Err(Problem::other("Press 8 keys at most together"));
    }

    let has_shift = names.iter().any(|name| name.eq_ignore_ascii_case("shift"));
    let keys = names.into_iter().map(|name| {
        let mut letters = name.chars();
        if let (Some(letter), None) = (letters.next(), letters.next()) {
            let letter = if has_shift {
                letter.to_ascii_uppercase()
            } else {
                letter
            };
            return Ok(of_character(letter));
        }

        let key = match name.to_ascii_lowercase().as_str() {
            "shift" => Some(SHIFT),
            "ctrl" => Some(CONTROL),
            "alt" => Some(ALT),
            "super" => Some(SUPER),
            "plus" => Some(of_character('+')),
            name => of_name(name),
        };
        key.ok_or_else(|| Problem::other(format!("There is no key \"{name}\"")))
    });
    keys.collect()
}

/// The desktop, as the agent has it for one call.
struct Screen {
    desktop: Desktop,
    state: State,
}

impl Screen {
    async fn open(server: &Server, chat: ChatId) -> Result<Self, Problem> {
        let desktop = server.runtime.desktop(chat).await?;
        let mut screen = Self {
            desktop,
            state: State::Starting,
        };
        let first = timeout(SHOWS_WITHIN, screen.next()).await;
        first.map_err(|_| Problem::other("The desktop did not answer. Try again"))??;
        Ok(screen)
    }

    async fn next(&mut self) -> Result<(), Problem> {
        let update = self.desktop.updates.recv().await;
        self.take_in(update.ok_or_else(closed)?)
    }

    /// Takes in what happened so far, and fails if the agent may not go on.
    fn catch_up(&mut self) -> Result<(), Problem> {
        loop {
            match self.desktop.updates.try_recv() {
                Ok(update) => self.take_in(update)?,
                Err(TryRecvError::Empty) => return self.check(),
                Err(TryRecvError::Disconnected) => return Err(closed()),
            }
        }
    }

    /// Fails as soon as a person took over, also if they hand it back right after: the agent
    /// has to look at what they changed.
    fn take_in(&mut self, update: Update) -> Result<(), Problem> {
        match update {
            Update::State { state, .. } => {
                self.state = state;
                if self.state == State::TakenOver {
                    return self.check();
                }
            }
            Update::Error(problem) => return Err(Problem::Other(problem)),
            Update::Refused(error) => return Err(Problem::Other(error.message)),
        }

        Ok(())
    }

    fn check(&self) -> Result<(), Problem> {
        Err(Problem::other(match &self.state {
            State::Idle | State::Agent => return Ok(()),
            State::TakenOver => {
                "A person took over the desktop. Leave it alone until they hand it back"
            }
            State::None | State::Stopped | State::Starting => {
                "The desktop does not run. open_on_desktop starts it with a program"
            }
            State::Off => {
                "Desktops are off on this chat's machine. A person can turn VNC on in Runtime's \
                 settings"
            }
            State::Missing(programs) => {
                let programs = programs.join(" and ");
                let problem = format!("The machine needs {programs} for a desktop");
                return Err(Problem::Other(problem));
            }
        }))
    }

    async fn start(&mut self) -> Result<(), Problem> {
        let failed = || Problem::other("The desktop did not start");
        let started = timeout(STARTS_WITHIN, async {
            if matches!(self.state, State::None | State::Stopped) {
                self.ask(Request::Command(Command::Start))?;
                self.next_state().await?;
            }

            while self.state == State::Starting {
                self.next().await?;
            }

            Ok::<_, Problem>(())
        });
        started.await.map_err(|_| failed())??;
        if matches!(self.state, State::None | State::Stopped) {
            let reason = timeout(REASON_WITHIN, self.next()).await;
            reason.map_err(|_| failed())??;
            return Err(failed());
        }

        self.check()
    }

    /// Skips why the desktop failed before, which is told to everyone who opens it.
    async fn next_state(&mut self) -> Result<(), Problem> {
        loop {
            let update = self.desktop.updates.recv().await;
            let update = update.ok_or_else(closed)?;
            let is_state = matches!(update, Update::State { .. });
            if !matches!(update, Update::Error(_)) {
                self.take_in(update)?;
            }

            if is_state {
                return Ok(());
            }
        }
    }

    fn ask(&self, request: Request) -> Result<(), Problem> {
        self.desktop.requests.send(request).map_err(|_| closed())
    }

    async fn settle(&mut self) {
        let end = Instant::now() + SETTLES_WITHIN;
        while Instant::now() < end {
            let moved = timeout(STILL_FOR, self.desktop.frames.changed()).await;
            if !matches!(moved, Ok(Ok(()))) {
                return;
            }
        }
    }

    async fn frame(&mut self) -> Result<Frame, Problem> {
        self.catch_up()?;
        let shown = self.desktop.frames.wait_for(Option::is_some);
        let shown = timeout(SHOWS_WITHIN, shown).await;
        let shown = shown.map_err(|_| Problem::other("The desktop shows nothing yet"))?;
        let frame = shown.map_err(|_| closed())?.clone();
        frame.ok_or_else(closed)
    }

    async fn picture(&mut self) -> Result<ToolOutput, Problem> {
        let frame = self.frame().await?;
        self.catch_up()?;
        let (width, height) = (frame.width, frame.height);
        let drawn = spawn_blocking(move || draw(&frame)).await;
        let drawn = drawn.map_err(|error| Problem::other(error.to_string()))?;
        let Picture {
            png,
            width: drawn_width,
            height: drawn_height,
        } = drawn?;
        let mut text = format!("The desktop is {width} x {height} pixels.");
        if drawn_width != u32::from(width) {
            let factor = f64::from(width) / f64::from(drawn_width);
            text += &format!(
                " The picture is smaller, {drawn_width} x {drawn_height}. Multiply positions in \
                 it by {factor:.3} to get those of the desktop."
            );
        }

        Ok(ToolOutput {
            text,
            image: Some(png),
            note: None,
        })
    }
}

fn closed() -> Problem {
    Problem::other("The desktop closed. Try again")
}

struct Picture {
    png: Vec<u8>,
    width: u32,
    height: u32,
}

/// As large as an answer can hold.
fn draw(frame: &Frame) -> Result<Picture, Problem> {
    let (width, height) = (u32::from(frame.width), u32::from(frame.height));
    let whole = RgbaImage::from_raw(width, height, frame.pixels.to_vec());
    let whole = whole.ok_or_else(|| Problem::other("The desktop sent a broken picture"))?;
    let whole = DynamicImage::from(whole).into_rgb8();
    let mut png = encode(&whole)?;
    let (mut shown_width, mut shown_height) = (width, height);
    while png.len() > LARGEST_PICTURE {
        shown_width = (shown_width * 3 / 4).max(1);
        shown_height = (height * shown_width / width).max(1);
        let smaller = imageops::resize(&whole, shown_width, shown_height, FilterType::Triangle);
        png = encode(&smaller)?;
    }

    Ok(Picture {
        png,
        width: shown_width,
        height: shown_height,
    })
}

fn encode(picture: &RgbImage) -> Result<Vec<u8>, Problem> {
    let mut png = Cursor::new(Vec::new());
    let written = picture.write_to(&mut png, ImageFormat::Png);
    written.map_err(|error| Problem::other(format!("The picture could not be made: {error}")))?;
    Ok(png.into_inner())
}

impl Server {
    /// Starts a program that shows its windows on the chat's desktop, which has to run. It
    /// ends, with all that it started, when the chat may do more or less than now.
    pub async fn run_on_desktop(&self, chat: ChatId, command: Vec<String>) -> Result<(), Problem> {
        let failed = |problem: String| {
            Problem::other(format!("The program did not start: {}", problem.trim()))
        };
        let rules = self.rules_of(chat).await?;
        let mut prepared = self.prepare(chat, Some(command.clone())).await?;
        if !shows_only_on_desktop(&prepared, chat, &command) {
            return Err(closed());
        }

        let environment = &mut prepared.environment;
        environment.remove("DISPLAY");
        environment.insert(
            "DBUS_SESSION_BUS_ADDRESS".to_owned(),
            "disabled:".to_owned(),
        );
        let mut child = process::Command::new(&prepared.program)
            .args(&prepared.arguments)
            .env_clear()
            .envs(&prepared.environment)
            .current_dir(&prepared.folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| failed(error.to_string()))?;
        let group = Group::of(&child);
        let errors = child.stderr.take();
        let (ended, early) = oneshot::channel();
        let server = self.clone();
        tokio::spawn(async move {
            let _group = group;
            let run = async {
                let said = match errors {
                    Some(errors) => last_of(errors).await,
                    None => String::new(),
                };
                (child.wait().await, said)
            };
            tokio::select! {
                end = run => drop(ended.send(end)),
                () = server.rules_change(chat, rules) => {}
            }
        });

        match timeout(FAILS_WITHIN, early).await {
            Ok(Ok((Ok(status), said))) if !status.success() => {
                let said = Some(said).filter(|said| !said.trim().is_empty());
                Err(failed(said.unwrap_or_else(|| status.to_string())))
            }
            Ok(Ok((Err(error), _))) => Err(failed(error.to_string())),
            Ok(Err(_)) => Err(failed("what this chat may do changed".to_owned())),
            _ => Ok(()),
        }
    }
}

/// Whether the program finds no other desktop than the chat's, such as that of the person.
/// Runtime puts a program under a policy into a sandbox, which knows only the chat's.
fn shows_only_on_desktop(prepared: &Terminal, chat: ChatId, command: &[String]) -> bool {
    let started = [&prepared.program].into_iter().chain(&prepared.arguments);
    let is_in_sandbox = !started.eq(command);
    let display = prepared.environment.get("WAYLAND_DISPLAY").map(Path::new);
    let display = display.and_then(Path::file_name);
    is_in_sandbox || display.is_some_and(|name| name == format!("{chat}.wl").as_str())
}

/// A program and all that it started, which end when this is dropped.
struct Group(Option<Pid>);

impl Group {
    fn of(leader: &process::Child) -> Self {
        let leader = leader.id().and_then(|id| i32::try_from(id).ok());
        Self(leader.and_then(Pid::from_raw))
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = kill_process_group(group, Signal::KILL);
        }
    }
}

/// Reads to the end, and keeps no more than the last of it.
async fn last_of(mut errors: impl AsyncRead + Unpin) -> String {
    let mut last = Vec::new();
    let mut buffer = [0; LARGEST_ERROR];
    while let Ok(read @ 1..) = errors.read(&mut buffer).await {
        last.extend_from_slice(&buffer[..read]);
        let extra = last.len().saturating_sub(LARGEST_ERROR);
        last.drain(..extra);
    }

    String::from_utf8_lossy(&last).into_owned()
}
