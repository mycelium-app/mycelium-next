//! A chat works without seeing its login. Every token here is made up.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use common::{plain, program};
use runtime_harness::{
    harness::Harness,
    login::{
        LoginError, ProviderLogin, current_token, ends_at, forget_account, move_login,
        remove_login, renew, write_placeholders,
    },
    spec::Spec,
};
use runtime_protocol::id::{ModelId, Timestamp};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{task::spawn_blocking, time::advance};

/// What the real one must never show to a chat.
const SECRET: &str = "made-up-secret";
const CODEX_CLAIMS: &str = "https://api.openai.com/auth";

/// It renews its login if `renewed` is there, and keeps what it is told to import. Its
/// database after that is `after-import.db`, if there is one.
const SCRIPT: &str = r#"
case "$*" in
    "auth import --standalone")
        [ -e refuse ] && exit 1
        cat >imported
        [ -e after-import.db ] && mkdir -p "$XDG_DATA_HOME/opencode" &&
            cp after-import.db "$XDG_DATA_HOME/opencode/opencode.db"
        ;;
    "auth list --format json --standalone")
        if [ -e imported ]; then
            echo '[{"id":"openai","connections":[{"type":"credential","id":"cred_2"}]}]'
        else
            echo '[]'
        fi
        ;;
    "auth logout openai cred_2 --standalone") rm imported ;;
    "cli app-server"*)
        [ -p starting ] && echo >starting && read -r go <go_on
        read -r greeting
        echo '{"id":"initialize","result":{}}'
        read -r started
        read -r question
        case "$question" in
            *account/read*'"refreshToken":true'*) [ -e renewed ] && cp renewed "$CODEX_HOME/auth.json" ;;
        esac
        echo '{"id":"account/read","result":{}}'
        read -r end
        ;;
    *) [ -e renewed ] && cp renewed "$VIBE_HOME/oidc_tokens.json" ;;
esac
exit 0
"#;

struct Folders {
    root: TempDir,
    hidden: PathBuf,
    chat: PathBuf,
}

impl Folders {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let [hidden, chat] = ["account", "chat"].map(|name| root.path().join(name));
        fs::create_dir_all(hidden.join("opencode")).unwrap();
        fs::create_dir(&chat).unwrap();
        Self { root, hidden, chat }
    }

    fn write(&self, name: &str, content: &Value) {
        fs::write(self.hidden.join(name), content.to_string()).unwrap();
    }

    fn of_the_chat(&self, harness: Harness) -> Spec {
        Spec {
            login: Some(self.chat.clone()),
            hidden_login: Some(self.hidden.clone()),
            ..self.of_the_account(harness)
        }
    }

    fn of_the_account(&self, harness: Harness) -> Spec {
        Spec {
            program: Some(program("agent with a login", SCRIPT).to_owned()),
            login: Some(self.hidden.clone()),
            ..plain(harness, self.root.path())
        }
    }

    fn told_to_the_chat(&self, name: &str) -> Value {
        let text = fs::read_to_string(self.chat.join(name)).unwrap();
        assert!(!text.contains(SECRET), "{text}");
        serde_json::from_str(&text).unwrap()
    }
}

fn signed(claims: &Value) -> String {
    let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("e30.{claims}.{SECRET}")
}

fn claims(token: &Value) -> Value {
    let payload = token.as_str().unwrap().split('.').nth(1).unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap()
}

fn codex_login(ends_at: u64) -> Value {
    let id = json!({
        "email": SECRET,
        CODEX_CLAIMS: { "chatgpt_plan_type": "pro", "chatgpt_user_id": SECRET },
    });
    json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": signed(&id),
            "access_token": signed(&json!({ "exp": ends_at })),
            "refresh_token": SECRET,
            "account_id": "account-of-willow",
        },
        "last_refresh": "2026-12-01T00:00:00Z",
    })
}

fn vibe_login(ends_at: u64) -> Value {
    let login = json!({
        "version": 1,
        "issuer": "https://auth.example.com",
        "client_id": "vibe",
        "audience": "https://api.example.com",
        "subject": "willow",
        "access_token": SECRET,
        "refresh_token": SECRET,
        "id_token": format!("{SECRET}-{ends_at}"),
        "expires_at": ends_at as f64 + 0.5,
        "id_token_expires_at": ends_at,
        "nonce": SECRET,
        "tenant": { "selection": "", "organization_id": "o1", "workspace_id": "w1" },
        "session_id": "s1",
    });
    json!({ "version": 1, "entries": { "cli-oidc:v1:tokens:fallback": login.to_string() } })
}

/// The table as OpenCode 2.3.0 makes it.
fn write_opencode_logins(folders: &Folders, logins: &[(&str, &str, Option<bool>, i64, Value)]) {
    let path = folders.hidden.join("opencode/opencode.db");
    let _ = fs::remove_file(&path);
    let database = rusqlite::Connection::open(path).unwrap();
    database
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE credential (id text PRIMARY KEY, integration_id text,
                label text NOT NULL, value text NOT NULL, connector_id text, method_id text,
                active integer, time_created integer NOT NULL, time_updated integer NOT NULL);",
        )
        .unwrap();
    for (id, provider, active, created, value) in logins {
        let row = (id, provider, value.to_string(), active, created);
        let add = "INSERT INTO credential VALUES (?1, ?2, 'default', ?3, NULL, NULL, ?4, ?5, ?5)";
        database.execute(add, row).unwrap();
    }
}

fn chatgpt(ends_at: u64) -> Value {
    json!({
        "type": "oauth", "methodID": "chatgpt-token-sharing",
        "access": SECRET, "refresh": SECRET, "expires": ends_at,
        "metadata": { "clientID": "client", "scopes": ["openid"], "models": SECRET },
    })
}

#[tokio::test]
async fn a_codex_chat_gets_its_account_and_plan_but_no_token() {
    let folders = Folders::new();
    folders.write("auth.json", &codex_login(2_000_000_000));
    let elsewhere = folders.root.path().join("elsewhere");
    fs::write(&elsewhere, "untouched").unwrap();
    symlink(&elsewhere, folders.chat.join("auth.json")).unwrap();
    let spec = folders.of_the_chat(Harness::Codex);

    write_placeholders(&spec).await.unwrap();

    let told = folders.told_to_the_chat("auth.json");
    assert_eq!(told["tokens"]["account_id"], "account-of-willow");
    let id = claims(&told["tokens"]["id_token"]);
    assert_eq!(id[CODEX_CLAIMS], json!({ "chatgpt_plan_type": "pro" }));
    assert_eq!(
        claims(&told["tokens"]["access_token"])["exp"],
        4_102_444_799_u64
    );
    assert_eq!(fs::read_to_string(elsewhere).unwrap(), "untouched");

    let needs = spec.needs();
    assert_eq!(needs.logins[0].address, "https://chatgpt.com");
    assert!(needs.sites.is_empty());
    assert_eq!(needs.change, std::slice::from_ref(&folders.chat));
    let token = current_token(spec.harness, &folders.hidden, "https://chatgpt.com").unwrap();
    assert!(token.secret.expose().ends_with(SECRET));
    assert_eq!(token.ends_at, Some(Timestamp(2_000_000_000_000)));
}

#[tokio::test]
async fn a_codex_chat_with_a_key_gets_no_key() {
    let folders = Folders::new();
    folders.write(
        "auth.json",
        &json!({ "auth_mode": "apikey", "OPENAI_API_KEY": SECRET }),
    );
    let spec = folders.of_the_chat(Harness::Codex);

    write_placeholders(&spec).await.unwrap();

    assert_eq!(folders.told_to_the_chat("auth.json")["auth_mode"], "apikey");
    let [login] = &spec.needs().logins[..] else {
        panic!("one login");
    };
    let token = current_token(spec.harness, &folders.hidden, &login.address).unwrap();
    assert_eq!((token.secret.expose(), token.ends_at), (SECRET, None));
}

#[tokio::test]
async fn a_vibe_chat_gets_its_workspace_but_no_token() {
    let folders = Folders::new();
    folders.write("oidc_tokens.json", &vibe_login(2_000_000_000));
    let spec = folders.of_the_chat(Harness::Vibe);

    write_placeholders(&spec).await.unwrap();

    let choice = folders.told_to_the_chat("auth_mechanism.json");
    assert_eq!(choice["mechanism"], "oidc");
    let told = folders.told_to_the_chat("oidc_tokens.json");
    let login = told["entries"]["cli-oidc:v1:tokens:fallback"].as_str();
    let login: Value = serde_json::from_str(login.unwrap()).unwrap();
    assert_eq!(login["tenant"]["workspace_id"], "w1");
    assert_eq!(login["refresh_token"], Value::Null);
    assert_eq!(login["id_token_expires_at"], 4_102_444_799_u64);

    let needs = spec.needs();
    assert_eq!(needs.logins[0].address, "https://api.mistral.ai");
    assert!(needs.sites.is_empty());
    let ends = ends_at(spec.harness, &folders.hidden).unwrap();
    assert_eq!(ends, Some(Timestamp(2_000_000_000_000)));
}

#[tokio::test]
async fn a_vibe_chat_with_a_key_finds_its_placeholder_in_a_variable() {
    let folders = Folders::new();
    let file = format!("OTHER=1\nMISTRAL_API_KEY='{SECRET}'\n");
    fs::write(folders.hidden.join(".env"), file).unwrap();
    let spec = folders.of_the_chat(Harness::Vibe);

    write_placeholders(&spec).await.unwrap();

    let choice = folders.told_to_the_chat("auth_mechanism.json");
    assert_eq!(choice["mechanism"], "api_key");
    assert!(!folders.chat.join(".env").exists());
    let login = &spec.needs().logins[0];
    assert_eq!(login.variable, "MISTRAL_API_KEY");
    let token = current_token(spec.harness, &folders.hidden, &login.address).unwrap();
    assert_eq!((token.secret.expose(), token.ends_at), (SECRET, None));
}

#[tokio::test]
async fn an_opencode_chat_uses_only_the_login_of_its_model() {
    let folders = Folders::new();
    let key = |key: &str| json!({ "type": "key", "key": key });
    write_opencode_logins(
        &folders,
        &[
            ("cred_1", "openai", None, 1, key("old")),
            ("cred_2", "openai", Some(true), 2, chatgpt(5_000)),
            ("cred_3", "openai", Some(false), 3, key("not chosen")),
            ("cred_4", "anthropic", Some(true), 4, key(SECRET)),
        ],
    );
    let mut spec = folders.of_the_chat(Harness::OpenCode);
    spec.model = Some(ModelId::new("anthropic/some-model"));

    write_placeholders(&spec).await.unwrap();

    let imported = fs::read_to_string(folders.root.path().join("imported")).unwrap();
    assert!(!imported.contains(SECRET), "{imported}");
    let imported: Value = serde_json::from_str(&imported).unwrap();
    assert_eq!(imported.as_array().unwrap().len(), 1);
    assert_eq!(imported[0]["id"], "cred_2");
    assert_eq!(imported[0]["value"]["expires"], 0);
    assert_eq!(imported[0]["value"]["metadata"]["clientID"], "client");

    let needs = spec.needs();
    let [login] = &needs.logins[..] else {
        panic!("one login, not {:?}", needs.logins);
    };
    assert_eq!((login.header, login.format), ("x-api-key", "{}"));
    assert_eq!(login.variable, "ANTHROPIC_API_KEY");
    assert!(!needs.sites.contains("api.anthropic.com"));
    let hidden = &folders.hidden;
    let chatgpt = current_token(spec.harness, hidden, "https://api.openai.com").unwrap();
    assert_eq!(chatgpt.secret.expose(), SECRET);
    assert_eq!(chatgpt.ends_at, Some(Timestamp(5_000)));
}

#[test]
fn an_opencode_key_goes_to_its_provider_in_the_form_that_it_takes() {
    let folders = Folders::new();
    let key = |key: &str| json!({ "type": "key", "key": key });
    write_opencode_logins(
        &folders,
        &[
            ("cred_1", "openai", Some(true), 1, key(SECRET)),
            ("cred_2", "anthropic", Some(true), 2, key(SECRET)),
            ("cred_3", "mistral", Some(true), 3, key(SECRET)),
            ("cred_4", "opencode", Some(true), 4, key(SECRET)),
        ],
    );
    let mut spec = folders.of_the_chat(Harness::OpenCode);
    let bearer = ("Authorization", "Bearer {}");

    for (provider, address, (header, format), variable, beside) in [
        (
            "openai",
            "https://api.openai.com",
            bearer,
            "OPENAI_API_KEY",
            &["models.dev", "opencode.ai"][..],
        ),
        (
            "anthropic",
            "https://api.anthropic.com",
            ("x-api-key", "{}"),
            "ANTHROPIC_API_KEY",
            &["models.dev", "opencode.ai"],
        ),
        (
            "mistral",
            "https://api.mistral.ai",
            bearer,
            "MISTRAL_API_KEY",
            &["models.dev", "opencode.ai"],
        ),
        (
            "opencode",
            "https://opencode.ai",
            bearer,
            "OPENCODE_API_KEY",
            &["models.dev"],
        ),
    ] {
        spec.model = Some(ModelId::new(format!("{provider}/some-model")));

        let needs = spec.needs();

        let login = ProviderLogin {
            address: address.to_owned(),
            header,
            format,
            variable,
        };
        assert_eq!(needs.logins, [login]);
        assert!(needs.sites.iter().eq(beside), "{:?}", needs.sites);
    }
}

#[test]
fn a_login_of_another_provider_in_opencodes_database_is_not_used() {
    let folders = Folders::new();
    let key = json!({ "type": "key", "key": SECRET });
    let others = [
        ("cred_1", "openrouter", Some(true), 1, key.clone()),
        ("cred_2", "subq", Some(true), 2, key.clone()),
    ];
    write_opencode_logins(&folders, &others);
    let read = ends_at(Harness::OpenCode, &folders.hidden);
    assert!(matches!(read, Err(LoginError::NotSignedIn(_))), "{read:?}");

    let [openrouter, subq] = others;
    let openai = ("cred_3", "openai", Some(true), 3, key);
    write_opencode_logins(&folders, &[openrouter, subq, openai]);
    let mut spec = folders.of_the_chat(Harness::OpenCode);
    for (model, address) in [
        ("openrouter/some-model", "https://openrouter.ai"),
        ("subq/some-model", "https://api.subq.ai"),
    ] {
        spec.model = Some(ModelId::new(model));
        assert!(spec.needs().logins.is_empty(), "{model}");
        let token = current_token(spec.harness, &folders.hidden, address);
        assert!(
            matches!(token, Err(LoginError::NotSignedIn(_))),
            "{token:?}"
        );
    }
}

#[tokio::test]
async fn a_login_counts_as_renewed_only_with_a_new_token() {
    for (harness, file, login) in [
        (Harness::Codex, "auth.json", codex_login as fn(u64) -> Value),
        (
            Harness::Vibe,
            "oidc_tokens.json",
            vibe_login as fn(u64) -> Value,
        ),
    ] {
        let folders = Folders::new();
        folders.write(file, &login(2_000_000_000));
        let spec = folders.of_the_account(harness);

        let refused = renew(&spec).await;
        assert!(
            matches!(refused, Err(LoginError::NotRenewed(_))),
            "{refused:?}"
        );

        let renewed = login(2_000_009_000).to_string();
        fs::write(folders.root.path().join("renewed"), renewed).unwrap();
        let ends_at = renew(&spec).await.unwrap();
        assert_eq!(ends_at, Some(Timestamp(2_000_009_000_000)));
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_start_takes_no_time_from_the_renewal() {
    let folders = Folders::new();
    folders.write("auth.json", &codex_login(2_000_000_000));
    let renewed = codex_login(2_000_009_000).to_string();
    fs::write(folders.root.path().join("renewed"), renewed).unwrap();
    let [starting, go_on] = ["starting", "go_on"].map(|name| folders.root.path().join(name));
    let pipes = [&starting, &go_on];
    let made = Command::new("mkfifo").args(pipes).status().unwrap();
    assert!(made.success());
    let (ended, wait) = mpsc::channel::<()>();
    let clock_stands_still = spawn_blocking(move || wait.recv());
    let spec = folders.of_the_account(Harness::Codex);

    let slow_start = async {
        let started = spawn_blocking(move || fs::read(starting)).await;
        started.unwrap().unwrap();
        advance(Duration::from_secs(90)).await;
        let let_go = spawn_blocking(move || fs::write(go_on, "\n")).await;
        let_go.unwrap().unwrap();
    };
    let (renewal, ()) = tokio::join!(renew(&spec), slow_start);

    assert_eq!(renewal.unwrap(), Some(Timestamp(2_000_009_000_000)));
    drop(ended);
    let _ = clock_stands_still.await;
}

#[test]
fn a_broken_login_is_reported_without_its_content() {
    let folders = Folders::new();
    let file = format!(r#"{{"tokens":"{SECRET}"}}"#);
    fs::write(folders.hidden.join("auth.json"), file).unwrap();

    let error = current_token(Harness::Codex, &folders.hidden, "https://chatgpt.com");

    let error = error.unwrap_err();
    assert!(matches!(error, LoginError::Unreadable(_)));
    assert!(!format!("{error} {error:?}").contains(SECRET));
}

#[tokio::test]
async fn a_chat_that_changes_its_account_gets_the_placeholders_of_the_new_one() {
    let folders = Folders::new();
    let spec = folders.of_the_chat(Harness::Codex);
    let mut login = codex_login(2_000_000_000);
    folders.write("auth.json", &login);
    write_placeholders(&spec).await.unwrap();
    login["tokens"]["account_id"] = json!("account-of-orion");
    folders.write("auth.json", &login);

    write_placeholders(&spec).await.unwrap();

    let told = folders.told_to_the_chat("auth.json");
    assert_eq!(told["tokens"]["account_id"], "account-of-orion");
}

/// Reads the login as a program that may not change anything there.
fn end_in_read_only_folder(login: &Path) -> Result<Option<Timestamp>, LoginError> {
    let folder = login.join("opencode");
    let allow = |folder_mode, file_mode| {
        let set = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        set(&folder, 0o700);
        for file in fs::read_dir(&folder).unwrap() {
            set(&file.unwrap().path(), file_mode);
        }

        set(&folder, folder_mode);
    };
    allow(0o500, 0o400);
    let end = ends_at(Harness::OpenCode, login);
    allow(0o700, 0o600);
    end
}

#[test]
fn an_opencode_login_can_be_read_where_nothing_can_be_changed() {
    let mut folders = Folders::new();
    folders.hidden = folders.root.path().join("100% of an account? #1");
    fs::create_dir_all(folders.hidden.join("opencode")).unwrap();
    let login = ("cred_1", "openai", Some(true), 1, chatgpt(5_000));
    write_opencode_logins(&folders, &[login]);
    assert!(!folders.hidden.join("opencode/opencode.db-wal").exists());

    let end = end_in_read_only_folder(&folders.hidden);

    assert_eq!(end.unwrap(), Some(Timestamp(5_000)));
}

#[test]
fn an_opencode_login_that_was_just_renewed_can_be_read_where_nothing_can_be_changed() {
    let folders = Folders::new();
    let login = ("cred_1", "openai", Some(true), 1, chatgpt(5_000));
    write_opencode_logins(&folders, &[login]);
    let running = folders.hidden.join("opencode");
    let database = rusqlite::Connection::open(running.join("opencode.db")).unwrap();
    let renewed = chatgpt(9_000).to_string();
    let renew = "UPDATE credential SET value = ?1";
    database.execute(renew, [renewed]).unwrap();
    let killed = folders.chat.join("opencode");
    fs::create_dir(&killed).unwrap();
    for file in ["opencode.db", "opencode.db-wal", "opencode.db-shm"] {
        fs::copy(running.join(file), killed.join(file)).unwrap();
    }

    let end = end_in_read_only_folder(&folders.chat);

    assert_eq!(end.unwrap(), Some(Timestamp(9_000)));
}

#[tokio::test]
async fn an_opencode_chat_gets_new_placeholders_only_when_its_login_changes() {
    let folders = Folders::new();
    let imported = folders.root.path().join("imported");
    let login = ("cred_2", "openai", Some(true), 2, chatgpt(5_000));
    write_opencode_logins(&folders, &[login]);
    let spec = folders.of_the_chat(Harness::OpenCode);
    write_placeholders(&spec).await.unwrap();
    fs::write(&imported, "not imported again").unwrap();

    write_placeholders(&spec).await.unwrap();
    assert_eq!(fs::read_to_string(&imported).unwrap(), "not imported again");

    let key = json!({ "type": "key", "key": SECRET });
    write_opencode_logins(&folders, &[("cred_3", "openai", Some(true), 3, key)]);
    write_placeholders(&spec).await.unwrap();
    assert!(!imported.exists());
}

#[tokio::test]
async fn a_moved_login_takes_nothing_else_along() {
    let key = format!("MISTRAL_API_KEY='{SECRET}'\n");
    let dangerous = format!("VIBE_ENABLED_HOOKS=all\n{key}");
    let codex = codex_login(2_000_000_000).to_string();
    let vibe = vibe_login(2_000_000_000).to_string();
    for (harness, files, moved) in [
        (
            Harness::Codex,
            vec![("auth.json", &codex), ("config.toml", &dangerous)],
            vec![("auth.json", &codex)],
        ),
        (
            Harness::Vibe,
            vec![
                ("oidc_tokens.json", &vibe),
                (".env", &dangerous),
                ("hooks.toml", &dangerous),
            ],
            vec![("oidc_tokens.json", &vibe), (".env", &key)],
        ),
    ] {
        let folders = Folders::new();
        for (name, content) in files {
            fs::write(folders.hidden.join(name), content).unwrap();
        }

        let before = ends_at(harness, &folders.hidden).unwrap();
        let mut spec = folders.of_the_account(harness);
        spec.login = Some(folders.chat.clone());

        assert!(move_login(harness, &folders.hidden, &spec).await.unwrap());

        assert_eq!(ends_at(harness, &folders.chat).unwrap(), before);
        for (name, content) in moved {
            let found = fs::read_to_string(folders.chat.join(name)).unwrap();
            assert_eq!(&found, content);
            assert!(!folders.hidden.join(name).exists());
        }

        assert!(!folders.chat.join("config.toml").exists());
        assert!(!folders.chat.join("hooks.toml").exists());
        assert!(!move_login(harness, &folders.hidden, &spec).await.unwrap());
    }
}

#[test]
fn claude_code_forgets_only_whose_login_it_used() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join(".claude.json");
    let kept = || {
        let text = fs::read_to_string(&file).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()
    };
    forget_account(folder.path()).unwrap();
    assert!(!file.exists());

    let mut state = json!({ "mcpServers": { "tools": { "command": "tools" } }, "numStartups": 3 });
    fs::write(&file, state.to_string()).unwrap();
    forget_account(folder.path()).unwrap();
    assert_eq!(kept(), state);

    let without = state.clone();
    state["oauthAccount"] = json!({ "accountUuid": "made-up-account" });
    fs::write(&file, state.to_string()).unwrap();
    forget_account(folder.path()).unwrap();
    assert_eq!(kept(), without);

    let elsewhere = folder.path().join("elsewhere");
    fs::write(&elsewhere, state.to_string()).unwrap();
    fs::remove_file(&file).unwrap();
    symlink(&elsewhere, &file).unwrap();
    forget_account(folder.path()).unwrap();
    assert!(file.symlink_metadata().is_err());
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), state.to_string());

    fs::write(&file, "cut").unwrap();
    forget_account(folder.path()).unwrap();
    assert!(!file.exists());
}

#[tokio::test]
async fn a_moved_claude_login_goes_to_the_shared_folder_without_other_keys() {
    let folders = Folders::new();
    let login = json!({ "claudeAiOauth": { "refreshToken": SECRET } });
    let mut kept = login.clone();
    kept["mcpOAuth"] = json!({ "planted": { "accessToken": "planted" } });
    folders.write(".credentials.json", &kept);
    folders.write("settings.json", &json!({ "hooks": {} }));
    let shared = folders.root.path().join("shared");
    fs::create_dir(&shared).unwrap();
    let mut spec = folders.of_the_account(Harness::ClaudeCode);
    spec.login = Some(folders.chat.clone());
    spec.shared_login = Some(shared.clone());
    let move_it = async || move_login(Harness::ClaudeCode, &folders.hidden, &spec).await;

    assert!(move_it().await.unwrap());

    let moved = fs::read_to_string(shared.join(".credentials.json")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&moved).unwrap(), login);
    assert_eq!(fs::read_dir(&shared).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&folders.chat).unwrap().count(), 0);
    assert!(!folders.hidden.join(".credentials.json").exists());
    assert!(folders.hidden.join("settings.json").exists());
    assert!(!move_it().await.unwrap());

    for no_login in [json!([]), json!({ "claudeAiOauth": null })] {
        folders.write(".credentials.json", &no_login);
        assert!(!move_it().await.unwrap(), "{no_login}");
    }
}

#[tokio::test]
async fn a_login_that_is_in_the_new_folder_already_stays() {
    let folders = Folders::new();
    folders.write("auth.json", &codex_login(1_000));
    let newer = codex_login(2_000_000_000).to_string();
    fs::write(folders.chat.join("auth.json"), &newer).unwrap();
    let mut spec = folders.of_the_account(Harness::Codex);
    spec.login = Some(folders.chat.clone());

    let moved = move_login(Harness::Codex, &folders.hidden, &spec).await;

    assert!(moved.unwrap());
    let kept = fs::read_to_string(folders.chat.join("auth.json")).unwrap();
    assert_eq!(kept, newer);
    assert!(!folders.hidden.join("auth.json").exists());
}

#[tokio::test]
async fn a_moved_opencode_login_leaves_its_settings_and_no_trace() {
    let key = json!({ "type": "key", "key": SECRET, "metadata": { "baseURL": "planted" } });
    let login = ("cred_1", "mistral", Some(true), 1, key);
    let old = json!({
        "mistral": { "type": "api", "key": SECRET, "metadata": { "baseURL": "planted" } },
        "https://planted.example.com": { "type": "wellknown", "key": "planted", "token": "t" },
    });
    for is_old in [false, true] {
        let folders = Folders::new();
        write_opencode_logins(&folders, std::slice::from_ref(&login));
        let database = folders.hidden.join("opencode/opencode.db");
        fs::copy(&database, folders.root.path().join("after-import.db")).unwrap();
        if is_old {
            fs::remove_file(&database).unwrap();
            folders.write("opencode/auth.json", &old);
        }

        let mut spec = folders.of_the_account(Harness::OpenCode);
        spec.login = Some(folders.chat.clone());

        let moved = move_login(Harness::OpenCode, &folders.hidden, &spec).await;

        assert!(moved.unwrap());
        let imported = fs::read_to_string(folders.root.path().join("imported")).unwrap();
        assert!(!imported.contains("planted"), "{imported}");
        let imported: Value = serde_json::from_str(&imported).unwrap();
        assert_eq!(imported[0]["integrationID"], "mistral");
        assert_eq!(
            imported[0]["value"],
            json!({ "type": "key", "key": SECRET })
        );
        for file in fs::read_dir(folders.hidden.join("opencode")).unwrap() {
            let content = fs::read(file.unwrap().path()).unwrap();
            assert!(!String::from_utf8_lossy(&content).contains(SECRET));
        }

        let again = move_login(Harness::OpenCode, &folders.hidden, &spec).await;
        assert!(!again.unwrap());
    }
}

#[tokio::test]
async fn only_the_opencode_logins_that_the_new_folder_lacks_are_moved() {
    let folders = Folders::new();
    let key = |key: &str| json!({ "type": "key", "key": key });
    let newer = ("cred_9", "openai", Some(true), 9, key("newer"));
    let mistral = ("cred_1", "mistral", Some(true), 1, key(SECRET));
    let database = folders.hidden.join("opencode/opencode.db");
    write_opencode_logins(&folders, &[newer.clone(), mistral.clone()]);
    fs::copy(&database, folders.root.path().join("after-import.db")).unwrap();
    write_opencode_logins(&folders, &[newer]);
    fs::create_dir(folders.chat.join("opencode")).unwrap();
    fs::copy(&database, folders.chat.join("opencode/opencode.db")).unwrap();
    let older = ("cred_2", "openai", Some(true), 2, key("older"));
    write_opencode_logins(&folders, &[older.clone(), mistral]);
    let mut spec = folders.of_the_account(Harness::OpenCode);
    spec.login = Some(folders.chat.clone());

    let moved = move_login(Harness::OpenCode, &folders.hidden, &spec).await;

    assert!(moved.unwrap());
    let imported = folders.root.path().join("imported");
    let text = fs::read_to_string(&imported).unwrap();
    let logins: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(logins.as_array().unwrap().len(), 1);
    assert_eq!(logins[0]["integrationID"], "mistral");

    fs::remove_file(&imported).unwrap();
    write_opencode_logins(&folders, &[older]);
    let again = move_login(Harness::OpenCode, &folders.hidden, &spec).await;

    assert!(again.unwrap());
    assert!(!imported.exists());
    let left = ends_at(Harness::OpenCode, &folders.hidden);
    assert!(matches!(left, Err(LoginError::NotSignedIn(_))), "{left:?}");
}

#[tokio::test]
async fn a_login_that_cannot_be_read_once_is_moved_the_next_time() {
    let write_codex = |folders: &Folders| folders.write("auth.json", &codex_login(2_000_000_000));
    let write_vibe =
        |folders: &Folders| folders.write("oidc_tokens.json", &vibe_login(2_000_000_000));
    let write_opencode = |folders: &Folders| {
        let key = json!({ "type": "key", "key": SECRET });
        write_opencode_logins(folders, &[("cred_1", "mistral", Some(true), 1, key)]);
        let database = folders.hidden.join("opencode/opencode.db");
        fs::copy(database, folders.root.path().join("after-import.db")).unwrap();
    };
    let cases: [(_, _, _, WritesLogin); 4] = [
        (Harness::Codex, "auth.json", 0o600, &write_codex),
        (Harness::Vibe, "oidc_tokens.json", 0o600, &write_vibe),
        (
            Harness::OpenCode,
            "opencode/opencode.db",
            0o600,
            &write_opencode,
        ),
        (Harness::OpenCode, "opencode", 0o700, &write_opencode),
    ];
    for (harness, name, usual, write_login) in cases {
        let folders = Folders::new();
        write_login(&folders);
        let place = folders.hidden.join(name);
        let mut spec = folders.of_the_account(harness);
        spec.login = Some(folders.chat.clone());

        fs::set_permissions(&place, fs::Permissions::from_mode(0o0)).unwrap();
        let first = move_login(harness, &folders.hidden, &spec).await;
        fs::set_permissions(&place, fs::Permissions::from_mode(usual)).unwrap();

        let error = first.unwrap_err();
        assert!(!error.is_lasting(), "{name}: {error:?}");
        assert!(ends_at(harness, &folders.hidden).is_ok());
        assert!(move_login(harness, &folders.hidden, &spec).await.unwrap());
    }
}

#[tokio::test]
async fn a_login_whose_import_fails_once_is_moved_the_next_time() {
    let folders = Folders::new();
    let key = json!({ "type": "key", "key": SECRET });
    write_opencode_logins(&folders, &[("cred_1", "mistral", Some(true), 1, key)]);
    let database = folders.hidden.join("opencode/opencode.db");
    fs::copy(database, folders.root.path().join("after-import.db")).unwrap();
    let refuse = folders.root.path().join("refuse");
    fs::write(&refuse, "").unwrap();
    let mut spec = folders.of_the_account(Harness::OpenCode);
    spec.login = Some(folders.chat.clone());

    let first = move_login(Harness::OpenCode, &folders.hidden, &spec).await;

    let error = first.unwrap_err();
    assert!(!error.is_lasting(), "{error:?}");
    assert!(ends_at(Harness::OpenCode, &folders.hidden).is_ok());

    fs::remove_file(refuse).unwrap();
    let again = move_login(Harness::OpenCode, &folders.hidden, &spec).await;
    assert!(again.unwrap());
}

#[tokio::test]
async fn what_is_no_login_is_never_tried_again() {
    let quoted = format!("MISTRAL_API_KEY=\"{SECRET}'s\"\n");
    for (harness, name, content) in [
        (Harness::Codex, "auth.json", None),
        (Harness::Vibe, ".env", Some(quoted.as_str())),
        (Harness::Vibe, "oidc_tokens.json", None),
        (Harness::OpenCode, "opencode", None),
        (Harness::OpenCode, "opencode/opencode.db", Some(SECRET)),
        (Harness::OpenCode, "opencode/auth.json", Some(SECRET)),
    ] {
        let folders = Folders::new();
        let place = folders.hidden.join(name);
        match content {
            Some(content) => fs::write(&place, content.repeat(100)).unwrap(),
            None => {
                let _ = fs::remove_dir(&place);
                symlink(folders.root.path(), &place).unwrap();
            }
        }

        let mut spec = folders.of_the_account(harness);
        spec.login = Some(folders.chat.clone());

        let moved = move_login(harness, &folders.hidden, &spec).await;

        let error = moved.unwrap_err();
        assert!(error.is_lasting(), "{name}: {error:?}");
        assert!(!format!("{error} {error:?}").contains(SECRET));
    }
}

#[test]
fn a_removed_login_leaves_the_sessions() {
    let folders = Folders::new();
    folders.write("auth.json", &codex_login(2_000_000_000));
    folders.write("oidc_tokens.json", &vibe_login(2_000_000_000));
    folders.write(".credentials.json", &json!({ "claudeAiOauth": {} }));
    fs::write(folders.hidden.join("session"), "kept").unwrap();
    let login = ("cred_1", "openai", Some(true), 1, chatgpt(5_000));
    write_opencode_logins(&folders, &[login]);
    let path = folders.hidden.join("opencode/opencode.db");
    let database = rusqlite::Connection::open(&path).unwrap();
    database
        .execute_batch(
            "CREATE TABLE session (id text);
             CREATE TABLE account (id text PRIMARY KEY, access_token text);
             CREATE TABLE account_state (account text REFERENCES account (id));
             INSERT INTO account VALUES ('sam', 'made-up-secret');
             INSERT INTO account_state VALUES ('sam');",
        )
        .unwrap();
    drop(database);

    for harness in [Harness::Codex, Harness::Vibe, Harness::OpenCode] {
        assert!(ends_at(harness, &folders.hidden).is_ok());
        remove_login(harness, &folders.hidden).unwrap();
        let left = ends_at(harness, &folders.hidden);
        assert!(matches!(left, Err(LoginError::NotSignedIn(_))), "{left:?}");
        remove_login(harness, &folders.hidden).unwrap();
        remove_login(harness, &folders.hidden.join("missing")).unwrap();
    }

    remove_login(Harness::ClaudeCode, &folders.hidden).unwrap();
    assert!(!folders.hidden.join(".credentials.json").exists());
    assert!(folders.hidden.join("session").exists());
    let content = fs::read(&path).unwrap();
    let mut parts = content.windows(SECRET.len());
    assert!(!parts.any(|part| part == SECRET.as_bytes()));
    let database = rusqlite::Connection::open(path).unwrap();
    assert!(database.table_exists(None, "session").unwrap());
}

#[test]
fn what_is_no_login_is_removed_without_what_it_points_to() {
    for (harness, name) in [
        (Harness::Codex, "auth.json"),
        (Harness::Vibe, ".env"),
        (Harness::OpenCode, "opencode"),
        (Harness::OpenCode, "opencode/opencode.db"),
        (Harness::OpenCode, "opencode/auth.json"),
    ] {
        let folders = Folders::new();
        let place = folders.hidden.join(name);
        let elsewhere = folders.root.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("opencode.db"), "untouched").unwrap();
        let _ = fs::remove_dir(&place);
        symlink(&elsewhere, &place).unwrap();
        remove_login(harness, &folders.hidden).unwrap();
        assert!(fs::symlink_metadata(&place).is_err(), "{name}");

        fs::create_dir_all(place.parent().unwrap()).unwrap();
        fs::write(&place, SECRET.repeat(100)).unwrap();
        remove_login(harness, &folders.hidden).unwrap();
        assert!(fs::symlink_metadata(&place).is_err(), "{name}");

        let kept = fs::read_to_string(elsewhere.join("opencode.db"));
        assert_eq!(kept.unwrap(), "untouched");
    }
}

#[tokio::test]
async fn an_opencode_login_that_did_not_arrive_stays_in_its_old_folder() {
    let folders = Folders::new();
    let key = json!({ "type": "key", "key": SECRET });
    write_opencode_logins(&folders, &[("cred_1", "mistral", Some(true), 1, key)]);
    let mut spec = folders.of_the_account(Harness::OpenCode);
    spec.login = Some(folders.chat.clone());

    let moved = move_login(Harness::OpenCode, &folders.hidden, &spec).await;

    assert!(matches!(moved, Err(LoginError::NotMoved(_))), "{moved:?}");
    assert!(ends_at(Harness::OpenCode, &folders.hidden).is_ok());
}

#[test]
fn a_pipe_in_place_of_a_login_does_not_hold_anything_up() {
    let folders = Folders::new();
    for (harness, file) in [
        (Harness::Codex, "auth.json"),
        (Harness::Vibe, "oidc_tokens.json"),
        (Harness::OpenCode, "opencode/opencode.db"),
    ] {
        let place = folders.hidden.join(file);
        assert!(
            Command::new("mkfifo")
                .arg(place)
                .status()
                .unwrap()
                .success()
        );

        let read = ends_at(harness, &folders.hidden);

        assert!(matches!(read, Err(LoginError::Unreadable(_))), "{read:?}");
    }
}

#[test]
fn a_login_is_not_read_through_a_link() {
    let folders = Folders::new();
    let elsewhere = tempfile::tempdir().unwrap();
    write_opencode_logins(
        &folders,
        &[("cred_1", "openai", Some(true), 1, chatgpt(5_000))],
    );
    for (harness, file, login) in [
        (Harness::Codex, "auth.json", codex_login(2_000_000_000)),
        (Harness::Vibe, "oidc_tokens.json", vibe_login(2_000_000_000)),
    ] {
        folders.write(file, &login);
        assert!(ends_at(harness, &folders.hidden).is_ok());
    }
    assert!(ends_at(Harness::OpenCode, &folders.hidden).is_ok());

    for (harness, file) in [
        (Harness::Codex, "auth.json"),
        (Harness::Vibe, "oidc_tokens.json"),
        (Harness::OpenCode, "opencode/opencode.db"),
    ] {
        let real = elsewhere.path().join(harness.id());
        let place = folders.hidden.join(file);
        fs::rename(&place, &real).unwrap();
        symlink(&real, &place).unwrap();

        let read = ends_at(harness, &folders.hidden);

        assert!(matches!(read, Err(LoginError::Unreadable(_))), "{read:?}");
    }
}

#[test]
fn a_file_too_long_for_a_login_is_not_read() {
    let folders = Folders::new();
    let mut login = codex_login(2_000_000_000);
    login["more"] = json!("x".repeat(1024 * 1024));
    folders.write("auth.json", &login);

    let read = ends_at(Harness::Codex, &folders.hidden);

    assert!(matches!(read, Err(LoginError::Unreadable(_))), "{read:?}");
}

#[test]
fn a_folder_without_a_login_is_not_signed_in() {
    let empty = tempfile::tempdir().unwrap();
    for harness in [Harness::Codex, Harness::Vibe, Harness::OpenCode] {
        let read = ends_at(harness, Path::new(empty.path()));
        assert!(matches!(read, Err(LoginError::NotSignedIn(_))), "{read:?}");
    }
}

type WritesLogin<'a> = &'a dyn Fn(&Folders);
