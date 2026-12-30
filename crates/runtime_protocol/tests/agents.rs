#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    agents::with_id,
    id::HarnessId,
    settings::{Account, AccountKind},
};

#[test]
fn an_agent_is_found_by_its_id() {
    for (id, name, signs_in) in [
        ("claude", "Claude Code", true),
        ("codex", "Codex", true),
        ("opencode", "OpenCode", false),
        ("vibe", "Mistral Vibe", true),
    ] {
        let agent = with_id(&HarnessId::new(id)).unwrap();
        assert_eq!(
            (agent.name, agent.signs_in_to_subscription),
            (name, signs_in)
        );
    }

    assert_eq!(with_id(&HarnessId::new("mock")), None);
}

#[test]
fn the_account_of_the_free_models_of_opencode_is_free() {
    let account = Account::opencode_free();

    assert_eq!(account.name, "OpenCode");
    let harness = HarnessId::new("opencode");
    assert_eq!(account.kind, AccountKind::Free { harness });
}
