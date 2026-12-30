//! Which version of an agent is installed, and which one its settings were read from.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    env, fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

use common::program;
use runtime_harness::{
    harness::Harness,
    settings::{installed_version, list},
};
use serde_json::Value;
use tempfile::TempDir;

/// A program that does what the file beside its name says.
struct StandIn {
    folder: TempDir,
    program: PathBuf,
}

impl StandIn {
    fn new(does: &str) -> Self {
        let folder = TempDir::new().unwrap();
        let path = folder.path().join("agent");
        symlink(program("pretend_versions", r#". "$0.does""#), &path).unwrap();
        fs::write(folder.path().join("agent.does"), does).unwrap();
        Self {
            folder,
            program: path,
        }
    }

    fn printing(line: &str) -> Self {
        Self::new(&format!("echo '{line}'"))
    }

    fn noted(&self, name: &str) -> String {
        let file = self.folder.path().join(name);
        fs::read_to_string(file).unwrap().trim_end().to_owned()
    }

    async fn asked(&self, harness: Harness) -> Option<String> {
        installed_version(harness, Some(&self.program)).await
    }
}

fn settings_from(harness: Harness) -> String {
    let list = match harness {
        Harness::ClaudeCode => include_str!("../src/settings/claude.json"),
        Harness::Codex => include_str!("../src/settings/codex.json"),
        Harness::OpenCode => include_str!("../src/settings/opencode.json"),
        Harness::Vibe => include_str!("../src/settings/vibe.json"),
        Harness::Mock => unreachable!(),
    };
    let list: Value = serde_json::from_str(list).unwrap();
    list["version"].as_str().unwrap().to_owned()
}

/// How each agent prints its version.
fn line(harness: Harness, version: &str) -> String {
    match harness {
        Harness::ClaudeCode => format!("{version} (Claude Code)"),
        Harness::Codex => format!("codex-cli {version}"),
        Harness::OpenCode => format!("opencode v{version}"),
        Harness::Vibe => format!("vibe-acp {version}"),
        Harness::Mock => unreachable!(),
    }
}

#[tokio::test]
async fn each_list_of_settings_names_the_version_it_was_read_from() {
    for harness in Harness::ALL {
        let listed = list(harness, Some(Path::new("/nowhere/program"))).await;

        assert_eq!(listed.version, Some(settings_from(harness)));
    }
}

#[tokio::test]
async fn each_agent_says_its_version_in_its_own_way() {
    for harness in Harness::ALL {
        let agent = StandIn::printing(&line(harness, "0.0.1"));

        assert_eq!(agent.asked(harness).await.as_deref(), Some("0.0.1"));
    }
}

#[tokio::test]
async fn a_version_alone_on_its_line_is_read_with_all_its_parts() {
    for version in ["0.0.1", "0.0.1-alpha.1", "0.0.1+build.7"] {
        let agent = StandIn::printing(version);

        assert_eq!(
            agent.asked(Harness::OpenCode).await.as_deref(),
            Some(version)
        );
    }
}

#[tokio::test]
async fn a_path_or_an_address_is_not_taken_for_a_version() {
    let words = "1.0/atlas 10.0.0.1:80 2.0@example.com 3.1\\orion";
    let alone = StandIn::printing(words);
    let followed = StandIn::printing(&format!("{words} 0.0.1"));

    assert_eq!(alone.asked(Harness::Vibe).await, None);
    assert_eq!(
        followed.asked(Harness::Vibe).await.as_deref(),
        Some("0.0.1")
    );
}

#[tokio::test]
async fn a_word_that_is_too_long_is_not_taken_for_a_version() {
    for (length, is_read) in [(64, true), (65, false)] {
        let word = format!("0.{}", "1".repeat(length - 2));
        let agent = StandIn::printing(&word);

        let found = agent.asked(Harness::Vibe).await;

        assert_eq!(found, is_read.then_some(word));
    }
}

#[tokio::test]
async fn a_warning_beside_the_version_does_not_count() {
    let agent = StandIn::new("echo 'warning: 9.9.9 is out' >&2\necho 0.0.1");

    let found = agent.asked(Harness::Vibe).await;

    assert_eq!(found.as_deref(), Some("0.0.1"));
}

#[tokio::test]
async fn an_agent_without_a_usable_answer_has_no_known_version() {
    for does in ["", "echo 'version unknown, build 7'", "echo 0.0.1\nexit 1"] {
        let agent = StandIn::new(does);

        assert_eq!(agent.asked(Harness::ClaudeCode).await, None, "{does}");
    }
}

#[tokio::test]
async fn codex_is_not_asked_for_the_version_of_its_adapter() {
    let agent = StandIn::new(
        r#"case "$*" in
  --version) echo 'codex-acp 9.9.9' ;;
  'cli -V') echo 'codex-cli 0.0.1' ;;
esac"#,
    );

    let found = agent.asked(Harness::Codex).await;

    assert_eq!(found.as_deref(), Some("0.0.1"));
}

#[tokio::test]
async fn an_agent_is_asked_in_an_empty_home_that_is_removed() {
    let agent = StandIn::new(
        r#"echo "$HOME" > "$0.home"
pwd -P > "$0.folder"
ls -A "$HOME" > "$0.holds"
echo 0.0.1"#,
    );

    agent.asked(Harness::Codex).await.unwrap();

    let home = agent.noted("agent.home");
    assert_ne!(Some(home.as_str().into()), env::var_os("HOME"));
    assert!(agent.noted("agent.folder").ends_with("/home"));
    assert_eq!(agent.noted("agent.holds"), "");
    assert!(!Path::new(&home).exists());
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_never_answers_has_no_known_version() {
    let agent = StandIn::new("exec tail -f /dev/null");

    assert_eq!(agent.asked(Harness::Vibe).await, None);
}

#[tokio::test]
async fn an_agent_that_is_not_installed_has_no_version() {
    let program = Path::new("/nowhere/program");

    for harness in Harness::ALL {
        assert_eq!(installed_version(harness, Some(program)).await, None);
    }
}
