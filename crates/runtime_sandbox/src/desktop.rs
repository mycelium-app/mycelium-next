//! The compositor of a chat's desktop and the server of its screen. Only Runtime gets
//! the screen. The chat's programs get a listener where the compositor hides what could
//! capture the screen or act for the person.

use std::{
    fs::{self, Permissions},
    io::{self, Stdin},
    net::Shutdown,
    os::{
        fd::AsFd,
        unix::{fs::PermissionsExt, net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    slice, thread,
    time::{Duration, Instant},
};

use anyhow::{Context, ensure};
use runtime_sandbox::{receive_descriptor, send_descriptor};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fd::BorrowedFd,
    net::{SendFlags, send},
    process::{Pid, Signal, kill_process_group, set_parent_process_death_signal},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::wl_registry::{self, WlRegistry},
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};

const TIME_TO_START: Duration = Duration::from_secs(15);
const TIME_BETWEEN_LOOKS: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 20_000_000,
};

/// Runs until Runtime closes the other end of the input, and tells it why if it cannot.
pub fn serve(sway: &Path, wayvnc: &Path) -> anyhow::Result<()> {
    let control = io::stdin();
    let served = run(&control, sway, wayvnc);
    if let Err(error) = &served {
        let _ = send(
            &control,
            format!("{error:#}").as_bytes(),
            SendFlags::NOSIGNAL,
        );
    }

    served
}

#[allow(unsafe_code)]
fn run(control: &Stdin, sway: &Path, wayvnc: &Path) -> anyhow::Result<()> {
    let listener = receive_descriptor(control)?.context("there is no listener")?;
    let private = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let root = private.path();
    let settings = root.join("sway.conf");
    fs::write(&settings, "xwayland disable\n")?;
    // SAFETY: this only makes one system call, which is allowed between a fork and a program.
    let program = |path: &Path| unsafe {
        let mut command = Command::new(path);
        command
            .env_clear()
            .env("HOME", root)
            .env("XDG_RUNTIME_DIR", root)
            // A script around `sway` starts a bus of its own if none is named.
            .env("DBUS_SESSION_BUS_ADDRESS", "disabled:")
            .pre_exec(|| Ok(set_parent_process_death_signal(Some(Signal::KILL))?))
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null());

        command
    };

    let deadline = Instant::now() + TIME_TO_START;
    let mut compositor = Running(
        program(sway)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_RENDERER", "pixman")
            .env("WLR_HEADLESS_OUTPUTS", "1")
            .arg("--config")
            .arg(settings)
            .spawn()?,
    );
    let displays = [root.join("wayland-1"), root.join("wayland-0")];
    let (display, connection) = compositor
        .first_connection(&displays, control, deadline)
        .context("sway did not start")?;
    let (closes_with_this_program, _open) = io::pipe()?;
    let answering = connection.try_clone()?;
    let (answered, waits) = io::pipe()?;
    let opened = thread::scope(|scope| {
        scope.spawn(move || {
            let left = deadline.saturating_duration_since(Instant::now());
            let left = Timespec::try_from(left).ok();
            let mut events = [
                PollFd::new(control, PollFlags::IN),
                PollFd::new(&answered, PollFlags::IN),
            ];
            let _ = poll(&mut events, left.as_ref());
            let _ = answering.shutdown(Shutdown::Both);
        });
        let opened = open_to_the_chat(
            connection,
            listener.as_fd(),
            closes_with_this_program.as_fd(),
        );
        drop(waits);

        opened
    });
    opened.context("sway cannot keep programs from the screen (it has to be 1.9 or later)")?;

    let screen = root.join("screen");
    let mut server = Running(
        program(wayvnc)
            .env("WAYLAND_DISPLAY", display)
            .args(["--render-cursor", "--disable-resizing", "--unix-socket"])
            .arg(&screen)
            .spawn()?,
    );
    let (_, viewer) = server
        .first_connection(slice::from_ref(&screen), control, deadline)
        .context("wayvnc did not start (it has to be 0.9 or later)")?;
    send_descriptor(control, viewer.as_fd())?;
    drop(viewer);

    poll(&mut [PollFd::new(control, PollFlags::IN)], None)?;

    Ok(())
}

/// A program with all that it starts, because `sway` can be a script around the real one.
struct Running(Child);

impl Running {
    fn first_connection<'a>(
        &mut self,
        sockets: &'a [PathBuf],
        control: &Stdin,
        deadline: Instant,
    ) -> anyhow::Result<(&'a Path, UnixStream)> {
        loop {
            for socket in sockets {
                if let Ok(connection) = UnixStream::connect(socket) {
                    return Ok((socket, connection));
                }
            }

            ensure!(self.0.try_wait()?.is_none(), "it ended");
            ensure!(Instant::now() < deadline, "it took too long");
            let mut asked_to_end = [PollFd::new(control, PollFlags::IN)];
            let asked_to_end = poll(&mut asked_to_end, Some(&TIME_BETWEEN_LOOKS))?;
            ensure!(asked_to_end == 0, "nobody waits for it any more");
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(group) = Pid::from_raw(self.0.id().cast_signed()) {
            let _ = kill_process_group(group, Signal::KILL);
        }

        let _ = self.0.wait();
    }
}

struct Answers;

impl Dispatch<WlRegistry, GlobalListContents> for Answers {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Answers: WpSecurityContextManagerV1);
delegate_noop!(Answers: WpSecurityContextV1);

/// The compositor treats everything that connects to `listener` as a sandboxed program,
/// until the other end of `closes` is gone.
fn open_to_the_chat(
    compositor: UnixStream,
    listener: BorrowedFd<'_>,
    closes: BorrowedFd<'_>,
) -> anyhow::Result<()> {
    let connection = Connection::from_socket(compositor)?;
    let (globals, mut answers) = registry_queue_init::<Answers>(&connection)?;
    let queue = answers.handle();
    let manager: WpSecurityContextManagerV1 = globals.bind(&queue, 1..=1, ())?;
    let context = manager.create_listener(listener, closes, &queue, ());
    context.set_sandbox_engine("mycelium_runtime".to_owned());
    context.commit();
    answers.roundtrip(&mut Answers)?;

    Ok(())
}
