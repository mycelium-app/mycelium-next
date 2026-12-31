//! What a sandbox has to open to an agent.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

use runtime_harness::{
    harness::Harness,
    spec::{Key, Provider, Spec, Start},
};
use runtime_protocol::{id::ModelId, settings::ApiFormat};

fn write_program(path: &Path, first_line: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, first_line).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn on_login(harness: Harness, program: &Path, login: &Path) -> Spec {
    Spec {
        harness,
        program: Some(program.to_owned()),
        wrapper: Vec::new(),
        port: None,
        login: Some(login.to_owned()),
        hidden_login: None,
        shared_login: None,
        only_free_models: false,
        provider: None,
        web_search: true,
        model: None,
        effort: None,
        options: Vec::new(),
        instructions: None,
        environment: Default::default(),
        git: Default::default(),
        shared_settings: Default::default(),
        settings: Default::default(),
        folder: "/work".to_owned(),
        start: Start::New,
        moved: None,
        mcp_servers: Vec::new(),
    }
}

#[test]
fn an_agent_reads_all_that_is_installed_with_it() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let packages = root.join("npm/lib/node_modules");
    let script = packages.join("agent/node_modules/deep/index.js");
    let python = root.join("python-3/bin/python3.14");
    let environment = root.join("tools/vibe");
    let link = root.join("bin/agent");
    write_program(&python, "");
    write_program(
        &script,
        &format!("#!{}/bin/python -I", environment.display()),
    );
    fs::create_dir_all(environment.join("bin")).unwrap();
    fs::write(environment.join("pyvenv.cfg"), "").unwrap();
    symlink(&python, environment.join("bin/python")).unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    symlink(&script, &link).unwrap();

    let needs = on_login(Harness::ClaudeCode, &link, &root.join("login")).needs();
    let read = [link, packages, root.join("python-3"), environment];
    assert_eq!(needs.read, read);
}

#[test]
fn an_agent_changes_its_login_folder_and_nothing_of_another() {
    let root = tempfile::tempdir().unwrap();
    let login = root.path().join("willow");
    let program = root.path().join("agent");
    write_program(&program, "");
    for (harness, changed) in [
        (Harness::ClaudeCode, login.clone()),
        (Harness::Codex, login.clone()),
        (Harness::OpenCode, login.join("opencode")),
        (Harness::Vibe, login.clone()),
    ] {
        let needs = on_login(harness, &program, &login).needs();
        assert_eq!(needs.change[0], changed);
        assert!(!needs.sites.is_empty());
        let folders = needs.change.iter().map(|path| path.display().to_string());
        assert!(
            !folders
                .into_iter()
                .any(|path| path.ends_with(".claude.json"))
        );
    }
}

#[test]
fn an_agent_with_a_shared_login_opens_nothing_else_of_the_account() {
    let root = tempfile::tempdir().unwrap();
    let [chat, account] = ["chat", "account"].map(|name| root.path().join(name));
    let mut spec = on_login(Harness::ClaudeCode, &root.path().join("agent"), &chat);
    spec.shared_login = Some(account.join("login"));

    assert_eq!(spec.needs().change, [chat, account.join("login")]);

    spec.login = Some(account.clone());
    assert_eq!(spec.needs().change, [account]);
}

#[test]
fn only_opencode_listens_on_a_port() {
    let root = tempfile::tempdir().unwrap();
    for (harness, ports) in [(Harness::OpenCode, vec![4100]), (Harness::Codex, vec![])] {
        let mut spec = on_login(harness, &root.path().join("agent"), root.path());
        assert!(spec.needs().ports.is_empty());
        let variables = spec.variables().len();
        spec.port = Some(4100);
        assert!(spec.needs().ports.iter().eq(&ports));
        assert_eq!(spec.variables().len() > variables, !ports.is_empty());
    }
}

/// It could put a link there, and the next sandbox would open where that leads.
#[test]
fn an_agent_cannot_replace_a_folder_it_changes() {
    let root = tempfile::tempdir().unwrap();
    for harness in Harness::ALL {
        let mut spec = on_login(harness, &root.path().join("agent"), root.path());
        spec.port = Some(4100);
        let change = spec.needs().change;
        for folder in &change {
            let mut others = change.iter().filter(|other| *other != folder);
            assert!(!others.any(|other| folder.starts_with(other)), "{change:?}");
        }
    }
}

#[test]
fn an_agent_on_a_provider_needs_no_site() {
    let root = tempfile::tempdir().unwrap();
    let mut spec = on_login(Harness::ClaudeCode, &root.path().join("agent"), root.path());
    spec.provider = Some(Provider {
        format: ApiFormat::AnthropicMessages,
        address: "http://127.0.0.1:4100".to_owned(),
        key: Key("chat-pass".to_owned()),
    });

    assert!(spec.needs().sites.is_empty());
}

#[test]
fn an_agent_on_its_own_login_reaches_its_provider_and_where_it_signs_in() {
    let root = tempfile::tempdir().unwrap();
    let openai = [
        "api.openai.com",
        "auth.openai.com",
        "chatgpt.com",
        "models.dev",
        "opencode.ai",
    ];
    let without_provider = ["models.dev", "opencode.ai"];
    for (harness, model, sites) in [
        (
            Harness::ClaudeCode,
            None,
            &["api.anthropic.com", "claude.ai", "platform.claude.com"][..],
        ),
        (
            Harness::Codex,
            None,
            &["api.openai.com", "auth.openai.com", "chatgpt.com"],
        ),
        (
            Harness::Vibe,
            None,
            &["api.mistral.ai", "auth.mistral.ai", "console.mistral.ai"],
        ),
        (Harness::OpenCode, None, &without_provider),
        (Harness::OpenCode, Some("openai/some-model"), &openai),
        (
            Harness::OpenCode,
            Some("anthropic/some-model"),
            &["api.anthropic.com", "models.dev", "opencode.ai"],
        ),
        (
            Harness::OpenCode,
            Some("mistral/some-model"),
            &["api.mistral.ai", "models.dev", "opencode.ai"],
        ),
        (
            Harness::OpenCode,
            Some("opencode/some-model"),
            &without_provider,
        ),
        (
            Harness::OpenCode,
            Some("openrouter/some-model"),
            &without_provider,
        ),
        (
            Harness::OpenCode,
            Some("subq/some-model"),
            &without_provider,
        ),
    ] {
        let mut spec = on_login(harness, &root.path().join("agent"), root.path());
        spec.model = model.map(ModelId::new);

        let needs = spec.needs();

        assert!(needs.sites.iter().eq(sites), "{model:?}: {:?}", needs.sites);
    }
}
