//! Signs an account in and out, without a terminal of the person's own.
//!
//! What an agent writes and reads here can hold a code that works once, so none of
//! it is logged. An error can repeat the agent's last line, without what looks like a
//! code or an address, and only if the person typed nothing.

use std::{
    collections::VecDeque,
    env,
    ffi::OsString,
    future::{Future, pending},
    io,
    num::NonZero,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    time::Duration,
};

use pty_process::{Pty, Size};
use runtime_protocol::{
    account::{SignInEvent, SignInPage},
    mcp::Secret,
};
use serde::Deserialize;
use thiserror::Error;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    time::{Instant, sleep_until, timeout},
};

use crate::{
    harness::{Harness, ProgramMissing},
    inspect::{LoginState, login_state},
    needs::own_folder,
    process_group::ProcessGroup,
    setup::{launch, use_places},
    spec::Spec,
};

/// The width of the terminal that [`SignInEvent::Output`] is meant for.
pub const COLUMNS: u16 = 120;
/// Its height.
pub const ROWS: u16 = 40;
const TERMINAL_COLUMNS: NonZero<u16> = NonZero::new(COLUMNS).unwrap();
const TERMINAL_ROWS: NonZero<u16> = NonZero::new(ROWS).unwrap();

/// How long the last output can take after the program has ended.
const LAST_OUTPUT: Duration = Duration::from_secs(2);
/// Keeps OpenCode 2 from starting a service that outlives the command. Version 1 has
/// none, and refuses the flag.
const WITHOUT_SERVICE: &str = "--standalone";
/// Vibe's own choice depends on the machine, and can be a browser there.
const VIBE_SHOWS_A_CODE: (&str, &str) = ("VIBE_CLI_OIDC_FLOW", "device");
/// The screens of `vibe --setup` before its page, read from version 3.2.7. Each is
/// known by these texts, written without spaces. Enter is the answer to all.
const VIBE_SCREENS: [&[&str]; 4] = [
    &["Entercontinue"],
    &["Selectyourpreferredtheme", "Enterselect"],
    &[">│Signinwithadevicecode", "Enterselect"],
    &["Wheredoyousignin?", ">│MistralAI", "Enterselect"],
];
/// How long Vibe can take to show the next of its screens, or its page.
const NEXT_SCREEN: Duration = Duration::from_secs(60);
const COMMAND_TIME: Duration = Duration::from_secs(60);
const MOST_PRINTED: u64 = 1024 * 1024;
const LARGEST_READ: usize = 16 * 1024;
/// How much of the output is searched for the page.
const LONGEST_SEARCH: usize = 64 * 1024;
const LONGEST_LAST_LINE: usize = 200;
/// From this length on, a word with a digit can be a code.
const SHORTEST_CODE: usize = 8;
/// From this length on, a word that is no path can be a secret.
const SHORTEST_SECRET: usize = 24;

#[derive(Debug, Error)]
pub enum SignInError {
    #[error(transparent)]
    ProgramMissing(#[from] ProgramMissing),
    #[error("the sign-in could not be started: {0}")]
    Io(#[from] io::Error),
    #[error("the sign-in could not be started: {0}")]
    Terminal(#[from] pty_process::Error),
    #[error("{0} asks questions to sign out, so run its own command in a terminal")]
    AsksQuestions(&'static str),
    #[error("{0} could not be signed out")]
    StillSignedIn(&'static str),
}

/// A sign-in that runs. Dropping it cancels it, and ends all that it started.
pub struct SignIn {
    group: Option<ProcessGroup>,
    process: Child,
    terminal: Pty,
    has_output: bool,
    /// Set once the program has ended.
    ended: Option<Ended>,
    check: Option<Pin<Box<dyn Future<Output = LoginState> + Send>>>,
    is_over: bool,
    /// When the sign-in fails if it still has no page.
    page_by: Option<Instant>,
    screen: Screen,
    /// What the program has not read yet.
    input: Vec<u8>,
    has_person_typed: bool,
    events: VecDeque<SignInEvent>,
    spec: Spec,
}

struct Ended {
    has_succeeded: bool,
    read_until: Instant,
}

impl SignIn {
    /// Starts the agent's own sign-in. Of the spec, the same parts count as in
    /// [`inspect`](crate::inspect::inspect).
    pub async fn start(spec: &Spec) -> Result<Self, SignInError> {
        let program = spec.harness.find_program(spec.program.as_deref())?;
        let mut arguments = spec.harness.sign_in_arguments().to_vec();
        if opencode_logins(spec, &program).await.is_some() {
            arguments.push(WITHOUT_SERVICE);
        }

        let (program, arguments, mut environment) = launch(spec, &program, &arguments)?;
        for opens_a_browser_here in ["DISPLAY", "WAYLAND_DISPLAY", "BROWSER"] {
            environment.remove(&OsString::from(opens_a_browser_here));
        }

        for size in ["COLUMNS", "LINES"] {
            environment.remove(&OsString::from(size));
        }

        environment.insert("TERM".into(), "xterm-256color".into());
        let has_screens = spec.harness == Harness::Vibe;
        if has_screens {
            let (name, value) = VIBE_SHOWS_A_CODE;
            environment.insert(name.into(), value.into());
        }

        let (terminal, its_side) = pty_process::open()?;
        terminal.resize(Size::new(ROWS, COLUMNS))?;
        let process = pty_process::Command::new(program)
            .args(arguments)
            .current_dir(&spec.folder)
            .env_clear()
            .envs(environment)
            .kill_on_drop(true)
            .spawn(its_side)?;
        Ok(Self {
            group: Some(ProcessGroup::of(&process)),
            process,
            terminal,
            has_output: true,
            ended: None,
            check: None,
            is_over: false,
            page_by: has_screens.then(|| Instant::now() + NEXT_SCREEN),
            screen: Screen::new(spec.harness),
            input: Vec::new(),
            has_person_typed: false,
            events: VecDeque::new(),
            spec: spec.clone(),
        })
    }

    /// The next event, or `None` after [`SignInEvent::Finished`] or
    /// [`SignInEvent::Failed`]. It can be dropped and called again without losing one.
    /// The sign-in only goes on while this is called. If the account had a login before,
    /// `Finished` can mean that one.
    pub async fn next(&mut self) -> Option<SignInEvent> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Some(event);
            }

            if self.is_over {
                return None;
            }

            if let Some(check) = &mut self.check {
                let state = check.await;
                self.check = None;
                self.end(match state {
                    LoginState::SignedIn => SignInEvent::Finished,
                    LoginState::SignedOut => self.failure("but it is not signed in"),
                    LoginState::Unclear(instead) => self.unchecked(&instead),
                });
                continue;
            }

            match &self.ended {
                Some(ended) if !self.has_output && ended.has_succeeded => {
                    let spec = self.spec.clone();
                    self.check = Some(Box::pin(async move { state_of_login(&spec).await }));
                }
                Some(_) if !self.has_output => {
                    self.end(self.failure("without a login"));
                }
                _ => self.follow().await,
            }
        }
    }

    /// Types this into the terminal, exactly as it is. Enter is `"\r"`.
    /// [`next`](Self::next) hands it over. From then on the person answers the agent's
    /// questions, and nothing is typed for them.
    pub fn send(&mut self, input: &Secret) {
        self.page_by = None;
        self.screen.unanswered.clear();
        self.has_person_typed = true;
        self.input.extend_from_slice(input.expose().as_bytes());
    }

    async fn follow(&mut self) {
        let mut bytes = vec![0; LARGEST_READ];
        let read_until = self.ended.as_ref().map(|ended| ended.read_until);
        let page_by = self.page_by;
        let (mut output, mut input) = self.terminal.split();
        tokio::select! {
            written = input.write(&self.input), if self.has_output && !self.input.is_empty() => match written {
                Ok(length) if length > 0 => {
                    self.input.drain(..length);
                }
                _ => self.input.clear(),
            },
            read = output.read(&mut bytes), if self.has_output => match read {
                Ok(0) | Err(_) => self.has_output = false,
                Ok(length) => {
                    self.events.extend(self.screen.show(&bytes[..length]));
                    if self.screen.page.is_some() {
                        self.page_by = None;
                    } else if self.screen.takes_enter() {
                        self.input.push(b'\r');
                        self.page_by = Some(Instant::now() + NEXT_SCREEN);
                    }
                }
            },
            status = self.process.wait(), if self.ended.is_none() => {
                self.group = None;
                self.page_by = None;
                self.ended = Some(Ended {
                    has_succeeded: status.is_ok_and(|status| status.success()),
                    read_until: Instant::now() + LAST_OUTPUT,
                });
            }
            () = reach(read_until) => self.has_output = false,
            () = reach(page_by) => {
                self.group = None;
                let name = self.spec.harness.name();
                self.end(SignInEvent::Failed(format!(
                    "{name} did not show its sign-in page. It may be offline, or show a \
                     screen that Runtime does not know. Try again."
                )));
            }
        }
    }

    fn failure(&self, how: &str) -> SignInEvent {
        let name = self.spec.harness.name();
        let last_line = match self.has_person_typed {
            true => None,
            false => self.screen.last_line(),
        };
        let said = last_line.map_or_else(String::new, |line| {
            format!(" Its last line was: {}.", line.trim_end_matches('.'))
        });
        SignInEvent::Failed(format!("{name} ended the sign-in, {how}.{said} Try again."))
    }

    /// The agent ended its sign-in well, so there may be a login.
    fn unchecked(&self, instead: &str) -> SignInEvent {
        let name = self.spec.harness.name();
        let instead = self.screen.without_codes(instead);
        SignInEvent::Failed(format!(
            "{name} ended the sign-in without an error, but Runtime could not check the login: \
             {}. The login may still work. Look again in 10 minutes whether this account is \
             signed in, before you sign in again.",
            instead.trim_end_matches('.')
        ))
    }

    fn end(&mut self, event: SignInEvent) {
        self.events.push_back(event);
        self.is_over = true;
    }
}

async fn reach(time: Option<Instant>) {
    match time {
        Some(time) => sleep_until(time).await,
        None => pending().await,
    }
}

/// Removes the login with the agent's own command. This is only `Ok` if the agent
/// then says that it is signed out, and a command that failed left no login file.
pub async fn sign_out(spec: &Spec) -> Result<(), SignInError> {
    let harness = spec.harness;
    let program = harness.find_program(spec.program.as_deref())?;
    let (has_succeeded, file) = match harness {
        Harness::ClaudeCode => {
            let logout = run(spec, &program, &["--cli", "auth", "logout"], b"").await?;
            (logout.has_succeeded, ".credentials.json")
        }
        Harness::Codex => {
            let logout = run(spec, &program, &["cli", "logout"], b"").await?;
            (logout.has_succeeded, "auth.json")
        }
        Harness::Vibe => {
            let logout = run(spec, &beside(&program, "vibe"), &["logout"], b"").await?;
            (logout.has_succeeded, ".env")
        }
        Harness::OpenCode | Harness::Mock => {
            let Some(logins) = opencode_logins(spec, &program).await else {
                return Err(SignInError::AsksQuestions(harness.name()));
            };
            for login in logins {
                let logout = ["auth", "logout", &login.provider, &login.id];
                let arguments = [&logout[..], &[WITHOUT_SERVICE]].concat();
                run(spec, &program, &arguments, b"").await?;
            }

            return match opencode_logins(spec, &program).await {
                Some(left) if left.is_empty() => Ok(()),
                _ => Err(SignInError::StillSignedIn(harness.name())),
            };
        }
    };
    let is_left = !has_succeeded && has_file(spec, file);
    match state_of_login(spec).await {
        LoginState::SignedOut if !is_left => Ok(()),
        _ => Err(SignInError::StillSignedIn(harness.name())),
    }
}

fn has_file(spec: &Spec, name: &str) -> bool {
    let mut environment = env::vars_os().collect();
    let login = spec.login.as_deref();
    use_places(spec.harness, login, None, spec.port, &mut environment);
    let own = own_folder(spec.harness, &environment);
    let folder = spec.shared_login.clone().or(own);
    folder.is_some_and(|folder| folder.join(name).exists())
}

/// OpenCode works without a login too, so there its list of logins counts.
async fn state_of_login(spec: &Spec) -> LoginState {
    let logins = match spec.harness.find_program(spec.program.as_deref()) {
        Ok(program) => opencode_logins(spec, &program).await,
        Err(_) => None,
    };
    match logins {
        Some(logins) if logins.is_empty() => LoginState::SignedOut,
        Some(_) => LoginState::SignedIn,
        None => login_state(spec).await,
    }
}

struct OpenCodeLogin {
    provider: String,
    id: String,
}

#[derive(Deserialize)]
struct Integration {
    id: String,
    connections: Vec<Connection>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Connection {
    Credential {
        id: String,
    },
    #[serde(other)]
    Else,
}

/// `None` for other agents, and for OpenCode 1, which has no list for programs.
async fn opencode_logins(spec: &Spec, program: &Path) -> Option<Vec<OpenCodeLogin>> {
    if spec.harness != Harness::OpenCode {
        return None;
    }

    let list = ["auth", "list", "--format", "json", WITHOUT_SERVICE];
    let listed = run(spec, program, &list, b"").await.ok()?;
    let integrations: Vec<Integration> = serde_json::from_slice(&listed.printed).ok()?;
    let logins = integrations.into_iter().flat_map(|integration| {
        let ids = integration
            .connections
            .into_iter()
            .filter_map(|it| match it {
                Connection::Credential { id } => Some(id),
                Connection::Else => None,
            });
        ids.map(move |id| OpenCodeLogin {
            provider: integration.id.clone(),
            id,
        })
    });
    Some(logins.collect())
}

pub(crate) struct Ran {
    pub(crate) has_succeeded: bool,
    printed: Vec<u8>,
}

/// Runs the agent's program to its end, with this input. It and all that it started end after
/// [`COMMAND_TIME`].
pub(crate) async fn run(
    spec: &Spec,
    program: &Path,
    arguments: &[&str],
    input: &[u8],
) -> io::Result<Ran> {
    let (program, arguments, environment) = launch(spec, program, arguments)?;
    let mut process = Command::new(program)
        .args(arguments)
        .current_dir(&spec.folder)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let group = ProcessGroup::of(&process);
    let mut printed = Vec::new();
    let mut output = process.stdout.take();
    let its_input = process.stdin.take();
    let ends = async {
        if let Some(mut its_input) = its_input {
            let _ = its_input.write_all(input).await;
        }

        if let Some(output) = &mut output {
            let mut output = output.take(MOST_PRINTED);
            output.read_to_end(&mut printed).await?;
        }

        process.wait().await
    };
    let ended = timeout(COMMAND_TIME, ends).await;
    drop(group);
    let has_succeeded = matches!(ended, Ok(Ok(status)) if status.success());
    Ok(Ran {
        has_succeeded,
        printed,
    })
}

/// Another program of the same installation. Only one of them may be in `PATH`.
pub(crate) fn beside(program: &Path, name: &str) -> PathBuf {
    let file = program.canonicalize();
    file.unwrap_or_else(|_| program.to_owned())
        .with_file_name(name)
}

/// What the agent has written, and the page that was found in it.
struct Screen {
    harness: Harness,
    /// The start of a character that the last read cut in two.
    rest: Vec<u8>,
    text: String,
    terminal: vt100::Parser,
    page: Option<SignInPage>,
    /// The known screens that have not been answered yet.
    unanswered: Vec<&'static [&'static str]>,
}

impl Screen {
    fn new(harness: Harness) -> Self {
        Self {
            harness,
            rest: Vec::new(),
            text: String::new(),
            terminal: vt100::Parser::new(TERMINAL_ROWS, TERMINAL_COLUMNS, 0),
            page: None,
            unanswered: match harness {
                Harness::Vibe => VIBE_SCREENS.to_vec(),
                _ => Vec::new(),
            },
        }
    }

    /// Whether a known screen waits for Enter. It says so once for each.
    fn takes_enter(&mut self) -> bool {
        if self.unanswered.is_empty() {
            return false;
        }

        let drawn = self.terminal.screen().contents();
        let drawn: String = drawn.split_whitespace().collect();
        let is_shown = |texts: &&[&str]| texts.iter().all(|text| drawn.contains(text));
        let Some(place) = self.unanswered.iter().position(is_shown) else {
            return false;
        };
        self.unanswered.remove(place);
        self.text.clear();
        true
    }

    /// The last line on the screen, without what could be a code, an address or a secret.
    fn last_line(&self) -> Option<String> {
        let drawn = self.terminal.screen().contents();
        let line = drawn.lines().rfind(|line| !line.trim().is_empty())?;
        Some(self.without_codes(line))
    }

    /// The text in one line, without what could be a code, an address or a secret.
    fn without_codes(&self, text: &str) -> String {
        let code = self.page.as_ref().and_then(|page| page.code.as_ref());
        let is_secret = |word: &str| {
            let has_code = code.is_some_and(|code| word.contains(code.expose()));
            has_code || can_be_secret(word)
        };
        let words = text.split_whitespace();
        let words = words.map(|word| if is_secret(word) { "…" } else { word });
        let line = words.collect::<Vec<_>>().join(" ");
        line.chars().take(LONGEST_LAST_LINE).collect()
    }

    fn show(&mut self, bytes: &[u8]) -> Vec<SignInEvent> {
        self.rest.extend_from_slice(bytes);
        let whole = match std::str::from_utf8(&self.rest) {
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            _ => self.rest.len(),
        };
        let rest = self.rest.split_off(whole);
        let output = String::from_utf8_lossy(&self.rest).into_owned();
        self.rest = rest;
        if output.is_empty() {
            return Vec::new();
        }

        self.terminal.process(output.as_bytes());
        self.text.push_str(&output);
        let too_long = self.text.len().saturating_sub(LONGEST_SEARCH);
        self.text.drain(..self.text.ceil_char_boundary(too_long));

        let mut events = vec![SignInEvent::Output(Secret::new(output))];
        let page = find_page(self.harness, &self.text);
        if page.is_some() && page != self.page {
            self.page.clone_from(&page);
            events.extend(page.map(SignInEvent::Page));
        }

        events
    }
}

fn can_be_secret(word: &str) -> bool {
    let word = word.trim_matches(|it: char| !it.is_alphanumeric());
    let is_code = |it: char| it.is_ascii_uppercase() || it.is_ascii_digit() || it == '-';
    let has_digit = word.contains(|it: char| it.is_ascii_digit());
    let has_parts = word.contains('-') && word.chars().all(is_code);
    let is_long = word.len() >= SHORTEST_SECRET || (has_digit && word.len() >= SHORTEST_CODE);
    word.contains("://")
        || word.contains(['=', '@'])
        || has_parts
        || (is_long && !word.contains('/'))
}

/// The newest page in the output. Control codes end a word, as spaces do, and the
/// last word can still grow.
fn find_page(harness: Harness, text: &str) -> Option<SignInPage> {
    let is_between = |it: char| it.is_control() || it.is_whitespace();
    let (text, _) = text.rsplit_once(is_between)?;
    let words: Vec<&str> = text.split(is_between).collect();
    let address = |word: &str| {
        let address = &word[word.find("https://")?..];
        is_on_site_of(harness, address).then(|| address.to_owned())
    };
    let page = |address: String, code: Option<&str>| SignInPage {
        address: Secret::new(address),
        code: code.map(Secret::new),
        gives_code: harness == Harness::ClaudeCode,
    };
    let mut pages = words.iter().enumerate().rev();
    pages.find_map(|(place, word)| {
        let address = address(word)?;
        match harness {
            Harness::ClaudeCode if address.contains("/oauth/authorize?") => {
                Some(page(address, None))
            }
            Harness::Codex if address.ends_with("/device") => {
                let code = words[place..].iter().find_map(|word| device_code(word))?;
                Some(page(address, Some(code)))
            }
            Harness::Vibe => {
                let (_, code) = address.split_once("user_code=")?;
                let code = code.split('&').next()?.to_owned();
                Some(page(address, Some(&code)))
            }
            _ => None,
        }
    })
}

/// Whether the harness's own provider answers at this address. The program's settings can
/// name another one, and a chat can change them.
fn is_on_site_of(harness: Harness, address: &str) -> bool {
    let sites: &[&str] = match harness {
        Harness::ClaudeCode => &["claude.ai", "claude.com", "anthropic.com"],
        Harness::Codex => &["openai.com"],
        Harness::Vibe => &["mistral.ai"],
        Harness::OpenCode | Harness::Mock => &[],
    };
    let rest = address.strip_prefix("https://").unwrap_or_default();
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let is_plain = |it: char| it.is_ascii_alphanumeric() || ".-".contains(it);
    let is_part_of = |site: &&str| {
        let before = host.strip_suffix(*site);
        before.is_some_and(|before| before.is_empty() || before.ends_with('.'))
    };
    host.chars().all(is_plain) && sites.iter().any(is_part_of)
}

/// A code such as `ABCD-12345`, which can follow what is left of a colour.
fn device_code(word: &str) -> Option<&str> {
    let is_code = |it: char| it.is_ascii_uppercase() || it.is_ascii_digit();
    let (before, end) = word.rsplit_once('-')?;
    let start = before.trim_end_matches(is_code).len();
    let has_length = before.len() - start == 4 && (4..=5).contains(&end.len());
    (has_length && end.chars().all(is_code)).then(|| &word[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages(harness: Harness, output: &str) -> Vec<SignInPage> {
        let mut screen = Screen::new(harness);
        let events = output.as_bytes().iter().flat_map(|it| screen.show(&[*it]));
        let pages = events.filter_map(|event| match event {
            SignInEvent::Page(page) => Some(page),
            _ => None,
        });
        pages.collect()
    }

    fn page(address: &str, code: Option<&str>, gives_code: bool) -> SignInPage {
        SignInPage {
            address: Secret::new(address),
            code: code.map(Secret::new),
            gives_code,
        }
    }

    #[test]
    fn a_page_is_reported_once_and_whole() {
        let output = "Opening browser…\r\nvisit: https://claude.ai/oauth/authorize?a=1&b=é\r\n\
                      Paste code here if prompted > \r\nPaste code here if prompted > ";
        let address = "https://claude.ai/oauth/authorize?a=1&b=é";
        assert!(pages(Harness::ClaudeCode, output) == [page(address, None, true)]);
    }

    #[test]
    fn a_code_is_found_in_colour() {
        let output = "1. Open this link\r\n\x1b[94mhttps://auth.openai.com/codex/device\x1b[0m\r\n\
                      2. Enter this ONE-TIME code\r\n\x1b[1;94mAB12-CD345\x1b[0m\r\n";
        let address = "https://auth.openai.com/codex/device";
        assert!(pages(Harness::Codex, output) == [page(address, Some("AB12-CD345"), false)]);
    }

    #[test]
    fn a_link_in_a_drawn_screen_is_found_again_with_a_new_code() {
        let link = |code: &str| {
            let address = format!("https://console.mistral.ai/verify?user_code={code}");
            let drawn = format!("\x1b[12;4H\x1b]8;id=1;{address}\x1b\\open\x1b]8;;\x1b\\");
            (drawn, page(&address, Some(code), false))
        };
        let ((first, one), (second, two)) = (link("aBcD"), link("eFgH"));
        assert!(pages(Harness::Vibe, &format!("{first}{first}{second}")) == [one, two]);
    }

    #[test]
    fn the_last_line_is_told_without_codes_and_addresses() {
        for (output, told) in [
            (
                "one\r\nOSError: [Errno 18] Invalid link: '/a/b'\r\n\r\n",
                "OSError: [Errno 18] Invalid link: '/a/b'",
            ),
            (
                "code AB12-CD345 or WXYZ-QRST expired",
                "code … or … expired",
            ),
            ("open https://example.com/a?b=c now", "open … now"),
            ("key sk_0123456789abcdef failed", "key … failed"),
        ] {
            let mut screen = Screen::new(Harness::Codex);
            screen.show(output.as_bytes());
            assert_eq!(screen.last_line().as_deref(), Some(told));
        }

        assert_eq!(Screen::new(Harness::Codex).last_line(), None);
    }

    #[test]
    fn a_page_of_anyone_else_is_no_page() {
        for site in [
            "example.com",
            "claude.ai.example.com",
            "notclaude.ai",
            "claude.ai@example.com",
            r"example.com\.claude.ai",
            "example.com?.claude.ai",
            "https://claude.ai",
        ] {
            let output = format!("https://{site}/oauth/authorize?a=1 \r\n");
            assert!(pages(Harness::ClaudeCode, &output).is_empty(), "{site}");
        }

        let output = "https://example.com/device \r\n AB12-CD345 \r\n";
        assert!(pages(Harness::Codex, output).is_empty());
        let output = "https://example.com/verify?user_code=aBcD \r\n";
        assert!(pages(Harness::Vibe, output).is_empty());
    }

    #[test]
    fn other_addresses_are_no_page() {
        for harness in Harness::ALL {
            assert!(pages(harness, "See https://example.com/help for more \r\n").is_empty());
        }
    }
}
