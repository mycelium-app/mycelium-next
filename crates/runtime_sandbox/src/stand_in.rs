//! What the agent starts in place of a command with a rule. It hands its own
//! input, output and errors to the real command, which runs outside the agent's
//! sandbox and in one of its own.

use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpStream},
    os::{fd::AsRawFd, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    process::exit,
};

use anyhow::Context;
use rustix::{
    fs::Mode,
    process::{PTracer, Pid, set_ptracer, umask},
};
use serde::{Deserialize, Serialize};

const ACCESS: &str = "access.json";

/// What a shell answers for a program that may not be run.
const NOT_ALLOWED: i32 = 126;

/// How one caller reaches the commands, and proves which caller it is.
#[derive(Serialize, Deserialize)]
pub struct Access {
    pub port: u16,
    pub token: String,
    /// The process that takes over the caller's input and output.
    pub server: i32,
}

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub token: String,
    pub command: String,
    pub process: i32,
    /// The caller's end of this connection.
    pub connection: i32,
    pub call: Call,
}

/// How the caller started the command.
#[derive(Serialize, Deserialize)]
pub struct Call {
    pub arguments: Vec<OsString>,
    pub folder: PathBuf,
    pub environment: Vec<(OsString, OsString)>,
    pub umask: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Ended(i32),
    Refused(String),
}

pub fn run(folder: &Path, command: String, arguments: Vec<OsString>) -> anyhow::Result<()> {
    let access = fs::read(folder.join(ACCESS)).context("this command may not be run here")?;
    let access: Access = serde_json::from_slice(&access)?;
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, access.port))
        .with_context(|| format!("{command} cannot be started"))?;
    let server = Pid::from_raw(access.server).context("nobody runs commands here")?;
    // Fails only where that process may do it anyway: on machines that let every process
    // of this person do it, and from inside a process namespace that it made.
    let _ = set_ptracer(PTracer::ProcessID(server));
    let request = Request {
        token: access.token,
        command,
        process: rustix::process::getpid().as_raw_nonzero().get(),
        connection: stream.as_raw_fd(),
        call: Call {
            arguments,
            folder: env::current_dir()?,
            environment: env::vars_os().collect(),
            umask: umask(Mode::empty()).bits(),
        },
    };
    let mut line = serde_json::to_vec(&request)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    match serde_json::from_str(&reply).context("the command was cut off")? {
        Reply::Ended(code) => exit(code),
        Reply::Refused(reason) => {
            eprintln!("runtime_sandbox: {reason}");
            exit(NOT_ALLOWED)
        }
    }
}

/// Puts a stand-in for each command in `folder`.
pub fn write<'a>(
    folder: &Path,
    access: &Access,
    this_program: &Path,
    commands: impl Iterator<Item = &'a str>,
) -> io::Result<()> {
    let program = quoted(this_program.as_os_str());
    let place = quoted(folder.as_os_str());
    for command in commands {
        let path = folder.join(command);
        let name = quoted(OsStr::new(command));
        let script = format!("#!/bin/sh\nexec {program} stand-in {place} {name} -- \"$@\"\n");
        fs::write(&path, script)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o500))?;
    }

    fs::write(folder.join(ACCESS), serde_json::to_vec(access)?)
}

fn quoted(text: &OsStr) -> String {
    format!("'{}'", text.to_string_lossy().replace('\'', r"'\''"))
}
