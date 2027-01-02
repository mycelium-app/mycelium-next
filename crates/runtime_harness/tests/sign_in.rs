//! Signing in and out, with an agent that only knows one code.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs::{self, File},
    io::Read,
    path::Path,
    process::Command,
    time::Duration,
};

use common::{plain, program};
use runtime_harness::{
    harness::Harness,
    sign_in::{COLUMNS, ROWS, SignIn, SignInError, sign_out},
    spec::Spec,
};
use runtime_protocol::{
    account::{SignInEvent, SignInPage},
    mcp::Secret,
};
use tempfile::TempDir;
use tokio::{task::spawn_blocking, time::timeout};

const PATIENCE: Duration = Duration::from_secs(20);
const ADDRESS: &str = "https://claude.ai/oauth/authorize?code=true";

/// It keeps its login as a file in its folder. With `--standalone` it is OpenCode 2,
/// which has a file for each login. With `--setup` it is Vibe, whose screens wait for
/// Enter, and it notes in `pressed` which of them got it.
const SCRIPT: &str = r#"
answer() {
    read -r question
    printf '{"jsonrpc":"2.0","id":"%s","result":%s}\n' "$1" "$2"
}
case "$*" in
    *--standalone) [ -e old ] && exit 1 ;;
esac
case "$*" in
    "auth list --format json --standalone")
        printf '[{"id":"env","connections":[{"type":"env","name":"KEY"}]}'
        for login in cred_*; do
            [ -e "$login" ] || continue
            printf ',{"id":"acme","connections":[{"type":"credential","id":"%s"}]}' "$login"
        done
        echo ']'
        ;;
    "auth logout acme "*" --standalone") [ -e stuck ] || rm -f "$4" ;;
    "auth login --standalone")
        read -r kind
        [ "$kind" = kept ] && touch cred_3
        exit 0
        ;;
    --setup)
        [ -e crashes ] && { printf '\033[2Jfirst\r\nOSError: Invalid cross-device link\r\n'; exit 1; }
        pressed() { read -r key; echo "$1" >>pressed; }
        [ -e strange ] && { printf '\033[2;47HAccept\033[2;54Hthe terms  Enter accept'; pressed strange; }
        printf '\033[24;49H     \033[1mEnter\033[22m\033[2m continue\033[22m     '
        pressed welcome
        printf '\033[2;47HSelect\033[2;54Hyour\033[2;59Hpreferred\033[2;69Htheme'
        printf '\033[9;78H\033[1mEnter\033[22m\033[2m select'
        pressed theme
        code=' ' key='>'
        [ "$VIBE_CLI_OIDC_FLOW" = device ] && [ ! -e undecided ] && { code='>' key=' '; }
        printf '\033[14;28HChoose your sign in method'
        printf '\033[18;26H%s\033[18;28H│\033[18;30H\033[1mSign in with a device code' "$code"
        printf '\033[25;26H%s\033[25;28H│\033[25;30HUse an API key' "$key"
        printf '\033[30;30H/jk navigate  Enter select  Esc back'
        pressed device
        other=' ' mistral='>'
        [ -e elsewhere ] && { other='>' mistral=' '; }
        printf '\033[14;28HSign in\033[K'
        printf '\033[16;28HWhere do they sign in'
        printf '\033[16;37Hyou\033[16;40H sign in?\033[K'
        printf '\033[18;26H%s\033[18;28H│\033[18;30HMistral AI\033[K' "$mistral"
        printf '\033[25;26H%s\033[25;28H│\033[25;30HOther\033[K' "$other"
        printf '\033[31;30Hasked'
        pressed place
        printf '\033]8;id=1;https://console.mistral.ai/verify?user_code=aBcD\033\\open\033]8;;\033\\'
        pressed page
        ;;
    *login)
        [ -p left ] && { trap "" HUP; sleep 60 >left & read -r code; touch login; exit 0; }
        [ -e busy ] && { yes | head -c 300000; read -r code; touch login; exit 0; }
        [ -p helper ] && { sleep 60 >helper & wait; }
        echo "size $(stty size)"
        echo "visit: https://claude.ai/oauth/authorize?code=true"
        read -r code
        [ "$code" = refused ] && exit 1
        [ "$code" = forgotten ] || touch login
        echo "last words"
        ;;
    *logout) [ -e broken ] && { rm -f login; exit 1; }; [ -e stuck ] || rm -f login ;;
    *)
        [ -e check ] && { . ./check; exit 0; }
        state=unauthenticated
        [ -e login ] && state=authenticated
        capabilities='{"auth":{"status":{}},"session":{}}'
        info='{"name":"agent","version":"1"}'
        answer initialize "{\"protocolVersion\":2,\"info\":$info,\"capabilities\":$capabilities}"
        answer auth/status "{\"state\":\"$state\"}"
        ;;
esac
"#;

fn agent(folder: &Path) -> Spec {
    Spec {
        program: Some(program("sign in agent", SCRIPT).to_owned()),
        ..plain(Harness::ClaudeCode, folder)
    }
}

async fn next(sign_in: &mut SignIn) -> Option<SignInEvent> {
    timeout(PATIENCE, sign_in.next()).await.unwrap()
}

/// Answers the page with this code. What was written, and how it ended.
async fn signs_in_with(folder: &Path, code: &str) -> (String, SignInEvent) {
    let mut sign_in = SignIn::start(&agent(folder)).await.unwrap();
    let mut written = String::new();
    loop {
        match next(&mut sign_in).await.unwrap() {
            SignInEvent::Output(output) => written.push_str(output.expose()),
            SignInEvent::Page(page) => {
                assert!(written.contains(ADDRESS));
                assert!(
                    page == SignInPage {
                        address: Secret::new(ADDRESS),
                        code: None,
                        gives_code: true,
                    }
                );
                let input = Secret::new(format!("{code}\r"));
                sign_in.send(&input);
            }
            end => {
                assert!(next(&mut sign_in).await.is_none());
                return (written, end);
            }
        }
    }
}

#[tokio::test]
async fn a_person_signs_in_with_a_page_and_a_code() {
    let folder = TempDir::new().unwrap();
    let (written, end) = signs_in_with(folder.path(), "good").await;

    assert_eq!(end, SignInEvent::Finished);
    assert!(written.contains(&format!("size {ROWS} {COLUMNS}")));
    assert!(written.trim_end().ends_with("last words"));
}

#[tokio::test]
async fn a_sign_in_without_a_login_fails_and_repeats_no_code() {
    let folder = TempDir::new().unwrap();
    for code in ["refused", "forgotten"] {
        let (_, end) = signs_in_with(folder.path(), code).await;
        let SignInEvent::Failed(reason) = end else {
            panic!("failed: {end:?}");
        };
        assert!(reason.starts_with("Claude Code") && !reason.contains(code));
    }
}

fn vibe(folder: &Path) -> Spec {
    Spec {
        harness: Harness::Vibe,
        ..agent(folder)
    }
}

#[tokio::test]
async fn vibe_gets_to_its_page_without_a_person() {
    let folder = TempDir::new().unwrap();
    let mut sign_in = SignIn::start(&vibe(folder.path())).await.unwrap();
    let page = loop {
        match next(&mut sign_in).await.unwrap() {
            SignInEvent::Output(_) => {}
            SignInEvent::Page(page) => break page,
            end => panic!("ended: {end:?}"),
        }
    };

    let expected = SignInPage {
        address: Secret::new("https://console.mistral.ai/verify?user_code=aBcD"),
        code: Some(Secret::new("aBcD")),
        gives_code: false,
    };
    assert!(page == expected);
    let pressed = fs::read_to_string(folder.path().join("pressed")).unwrap();
    assert_eq!(pressed, "welcome\ntheme\ndevice\nplace\n");
}

#[tokio::test]
async fn a_screen_of_vibe_that_nobody_knows_is_not_answered() {
    for (screen, last_words, answered) in [
        ("strange", "Enter accept", ""),
        ("undecided", "Esc back", "welcome\ntheme\n"),
        ("elsewhere", "asked", "welcome\ntheme\ndevice\n"),
    ] {
        let folder = TempDir::new().unwrap();
        fs::write(folder.path().join(screen), "").unwrap();
        let mut sign_in = SignIn::start(&vibe(folder.path())).await.unwrap();
        let mut written = String::new();
        while !written.contains(last_words) {
            match next(&mut sign_in).await.unwrap() {
                SignInEvent::Output(output) => written.push_str(output.expose()),
                other => panic!("{screen}: {other:?}"),
            }
        }

        tokio::time::pause();
        let end = sign_in.next().await;
        tokio::time::resume();
        let Some(SignInEvent::Failed(reason)) = end else {
            panic!("{screen}: {end:?}");
        };
        assert!(reason.starts_with("Mistral Vibe did not show"));
        assert!(sign_in.next().await.is_none());
        let pressed = fs::read_to_string(folder.path().join("pressed"));
        assert_eq!(pressed.unwrap_or_default(), answered, "{screen}");
    }
}

/// It reads a question and says nothing more.
const HANGS: &str = "read -r question; : >hangs; while read -r question; do :; done";

/// Signs in, then checks the login with an agent that does this when it is asked for a
/// session. If it hangs, the time runs out once it does.
async fn is_checked_by(session: &str) -> SignInEvent {
    let folder = TempDir::new().unwrap();
    let greeting = r#"{"protocolVersion":2,"info":{"name":"agent","version":"1"},"capabilities":{"session":{"delete":{}}}}"#;
    let check = format!("answer initialize '{greeting}'\n{session}\n");
    fs::write(folder.path().join("check"), check).unwrap();
    if !session.contains(HANGS) {
        return signs_in_with(folder.path(), "good").await.1;
    }

    let pipe = folder.path().join("hangs");
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    let mut sign_in = SignIn::start(&agent(folder.path())).await.unwrap();
    sign_in.send(&Secret::new("good\r"));
    let mut written = String::new();
    while !written.contains("last words") {
        if let SignInEvent::Output(output) = next(&mut sign_in).await.unwrap() {
            written.push_str(output.expose());
        }
    }

    let clock_waits = spawn_blocking(move || File::open(pipe).unwrap());
    tokio::time::pause();
    let end = loop {
        match sign_in.next().await.unwrap() {
            SignInEvent::Output(_) => {}
            end => break end,
        }
    };
    clock_waits.await.unwrap();
    end
}

#[tokio::test]
async fn a_login_that_could_not_be_checked_is_not_called_missing() {
    let refuses = r#"read -r question
printf '{"jsonrpc":"2.0","id":"session/new","error":{"code":-31002,"message":"Invalid settings, see https://example.com/help."}}\n'"#;
    for (session, instead) in [
        (refuses, "it said: Invalid settings, see …"),
        ("read -r question", "it ended without an answer"),
        (HANGS, "it gave no answer in 90 seconds"),
    ] {
        let reason = format!(
            "Claude Code ended the sign-in without an error, but Runtime could not check the \
             login: {instead}. The login may still work. Look again in 10 minutes whether this \
             account is signed in, before you sign in again."
        );
        let end = is_checked_by(session).await;
        assert_eq!(end, SignInEvent::Failed(reason));
    }
}

#[tokio::test]
async fn an_agent_that_opened_a_session_is_signed_in_whatever_it_does_then() {
    let ends = r#"answer session/new '{"sessionId":"s1"}'"#;
    let hangs = format!("{ends}\n{HANGS}");
    for session in [ends, &hangs] {
        let end = is_checked_by(session).await;
        assert_eq!(end, SignInEvent::Finished, "{session}");
    }
}

#[tokio::test]
async fn a_sign_in_that_crashes_says_its_last_line() {
    let folder = TempDir::new().unwrap();
    fs::write(folder.path().join("crashes"), "").unwrap();
    let mut sign_in = SignIn::start(&vibe(folder.path())).await.unwrap();
    let end = loop {
        match next(&mut sign_in).await.unwrap() {
            SignInEvent::Output(_) => {}
            end => break end,
        }
    };

    let reason = "Mistral Vibe ended the sign-in, without a login. Its last line was: \
                  OSError: Invalid cross-device link. Try again.";
    assert_eq!(end, SignInEvent::Failed(reason.to_owned()));
}

#[tokio::test]
async fn a_dropped_sign_in_leaves_nothing_behind() {
    let folder = TempDir::new().unwrap();
    let pipe = folder.path().join("helper");
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());

    let sign_in = SignIn::start(&agent(folder.path())).await.unwrap();
    let open = spawn_blocking(move || File::open(pipe).unwrap());
    let mut helper = open.await.unwrap();
    drop(sign_in);
    let ended = spawn_blocking(move || helper.read_to_end(&mut Vec::new()));
    timeout(PATIENCE, ended).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn a_finished_sign_in_leaves_nothing_behind() {
    let folder = TempDir::new().unwrap();
    let pipe = folder.path().join("left");
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());

    let mut sign_in = SignIn::start(&agent(folder.path())).await.unwrap();
    let open = spawn_blocking(move || File::open(pipe).unwrap());
    let mut helper = open.await.unwrap();
    sign_in.send(&Secret::new("\r"));
    let mut end = None;
    while let Some(event) = next(&mut sign_in).await {
        end = Some(event);
    }

    assert_eq!(end, Some(SignInEvent::Finished));
    let ended = spawn_blocking(move || helper.read_to_end(&mut Vec::new()));
    timeout(PATIENCE, ended).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn a_long_input_does_not_stop_a_program_that_writes_first() {
    let folder = TempDir::new().unwrap();
    fs::write(folder.path().join("busy"), "").unwrap();
    let mut sign_in = SignIn::start(&agent(folder.path())).await.unwrap();
    sign_in.send(&Secret::new("line\r".repeat(40_000)));
    let mut end = None;
    while let Some(event) = next(&mut sign_in).await {
        end = Some(event);
    }

    assert_eq!(end, Some(SignInEvent::Finished));
}

#[tokio::test]
async fn signing_out_is_checked() {
    let folder = TempDir::new().unwrap();
    let agent = agent(folder.path());
    fs::write(folder.path().join("login"), "").unwrap();
    sign_out(&agent).await.unwrap();

    for name in ["login", "stuck"] {
        fs::write(folder.path().join(name), "").unwrap();
    }

    let refused = sign_out(&agent).await;
    assert!(matches!(refused, Err(SignInError::StillSignedIn(_))));
}

#[tokio::test]
async fn a_failed_sign_out_that_leaves_the_login_file_is_reported() {
    let folder = TempDir::new().unwrap();
    let agent = Spec {
        login: Some(folder.path().to_owned()),
        ..agent(folder.path())
    };
    for name in ["login", "broken", ".credentials.json"] {
        fs::write(folder.path().join(name), "").unwrap();
    }

    let refused = sign_out(&agent).await;
    assert!(matches!(refused, Err(SignInError::StillSignedIn(_))));

    fs::remove_file(folder.path().join(".credentials.json")).unwrap();
    sign_out(&agent).await.unwrap();
}

fn opencode(folder: &Path) -> Spec {
    Spec {
        harness: Harness::OpenCode,
        ..agent(folder)
    }
}

#[tokio::test]
async fn opencode_2_is_signed_out_of_every_login() {
    let folder = TempDir::new().unwrap();
    let agent = opencode(folder.path());
    for name in ["cred_1", "cred_2"] {
        fs::write(folder.path().join(name), "").unwrap();
    }

    sign_out(&agent).await.unwrap();
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);

    for name in ["cred_1", "stuck"] {
        fs::write(folder.path().join(name), "").unwrap();
    }

    let refused = sign_out(&agent).await;
    assert!(matches!(refused, Err(SignInError::StillSignedIn(_))));
}

#[tokio::test]
async fn opencode_is_signed_in_only_once_it_has_a_login() {
    let folder = TempDir::new().unwrap();
    let agent = opencode(folder.path());
    for (answer, is_kept) in [("dropped\r", false), ("kept\r", true)] {
        let mut sign_in = SignIn::start(&agent).await.unwrap();
        sign_in.send(&Secret::new(answer));
        let mut end = None;
        while let Some(event) = next(&mut sign_in).await {
            end = Some(event);
        }

        assert_eq!(end == Some(SignInEvent::Finished), is_kept);
    }
}

#[tokio::test]
async fn opencode_1_has_to_be_signed_out_in_a_terminal() {
    let folder = TempDir::new().unwrap();
    fs::write(folder.path().join("old"), "").unwrap();
    let agent = opencode(folder.path());
    let refused = sign_out(&agent).await;
    assert!(matches!(refused, Err(SignInError::AsksQuestions(_))));
}
