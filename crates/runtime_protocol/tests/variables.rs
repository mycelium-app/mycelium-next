use runtime_protocol::{
    id::HarnessId,
    variables::{is_refused_for, is_refused_for_any},
};

const HARNESSES: [&str; 5] = ["claude", "codex", "opencode", "vibe", "unknown"];

fn refused_for(harness: &str, name: &str) -> bool {
    is_refused_for(&HarnessId::new(harness), name)
}

#[test]
fn a_name_of_one_harness_is_allowed_for_another_and_refused_for_a_chat_that_can_move() {
    assert!(refused_for("codex", "OPENAI_API_KEY"));
    assert!(!refused_for("claude", "OPENAI_API_KEY"));
    assert!(is_refused_for_any("OPENAI_API_KEY"));
}

#[test]
fn common_names_are_refused_for_every_harness() {
    for name in [
        "PATH",
        "SHELL",
        "USER",
        "TMPDIR",
        "LD_PRELOAD",
        "GIT_SSH_COMMAND",
        "XDG_CONFIG_HOME",
        "MYCELIUM_RUNTIME_KEY",
    ] {
        for harness in HARNESSES {
            assert!(refused_for(harness, name), "{harness} {name}");
        }

        assert!(is_refused_for_any(name), "{name}");
    }
}

#[test]
fn case_does_not_count() {
    assert!(refused_for("unknown", "https_proxy"));
    assert!(refused_for("vibe", "vibe_providers"));
    assert!(is_refused_for_any("vibe_providers"));
}

#[test]
fn an_ordinary_name_is_not_refused() {
    for name in ["SITE_TOKEN", "GITHUB_TOKEN", "GROQ_API_KEY"] {
        assert!(!is_refused_for_any(name), "{name}");
    }
}

#[test]
fn only_opencode_refuses_the_address_of_another_provider() {
    for harness in HARNESSES {
        let is_refused = refused_for(harness, "GROQ_BASE_URL");
        assert_eq!(is_refused, harness == "opencode", "{harness}");
    }
}
