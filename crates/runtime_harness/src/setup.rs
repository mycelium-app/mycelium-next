//! Turns what Runtime decided into each agent's own settings.

use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use agent_client_protocol::v2::schema::{
    McpServer, Meta, SessionConfigOptionCategory, SystemPrompt,
};
use runtime_protocol::{
    harness::{Compaction, EFFORTS, MainSettings, Updates},
    id::{HarnessId, ModelId},
    providers,
    settings::{ApiFormat, Percent},
    variables::is_refused_for,
};
use serde_json::{Map, Value, json};
use tempfile::NamedTempFile;

use crate::{
    harness::Harness,
    needs::{Places, own_folder, variable},
    opencode_folder::{self, WITHOUT_PROJECT},
    plain_file::read_plain,
    settings::{chosen, own},
    spec::{GIVEN_PREFIX, Provider, Spec, VariableError},
};

/// What agents call a provider that Runtime gives them.
const PROVIDER: &str = "runtime";
/// How Claude Code lists a provider's model. It lists the names of its own models
/// too, but if a person's settings allow only some models, those stay its own.
const CLAUDE_DEFAULT: &str = "default";
/// What a tool may take after a person answered.
const TOOL_TIME: Duration = Duration::from_secs(5 * 60);
const CLAUDE_FILE_TOOLS: [&str; 6] = ["Read", "Edit", "Write", "NotebookEdit", "Glob", "Grep"];
const CLAUDE_COMMAND_TOOLS: [&str; 3] = ["Bash", "PowerShell", "Monitor"];
/// What Claude Code and Vibe give a command that asks for no limit.
const CLAUDE_READS_ADDED_FOLDERS: &str = "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD";
/// Longer instructions of a folder are left out.
const LONGEST_INSTRUCTIONS: u64 = 256 * 1024;
const USUAL_COMMAND_SECONDS: u32 = 120;
const CODEX_CHARACTERS_PER_TOKEN: u32 = 4;
/// Vibe's tools that make it start turns nobody asked for.
const VIBE_TURN_TOOLS: [&str; 4] = ["cron", "create_goal", "get_goal", "update_goal"];
/// Codex's own commands do not read `CODEX_CONFIG`.
const CODEX_COMMAND_WITHOUT_USAGE_DATA: [&str; 4] = [
    "-c",
    "analytics.enabled=false",
    "-c",
    "feedback.enabled=false",
];
pub(crate) const CLAUDE_NO_UPDATES: &str = "DISABLE_AUTOUPDATER";
pub(crate) const OPENCODE_NO_UPDATES: &str = "OPENCODE_DISABLE_AUTOUPDATE";
const KEY_VARIABLE: &str = "MYCELIUM_RUNTIME_KEY";
pub(crate) const OPENCODE_CONFIG: &str = "OPENCODE_CONFIG_CONTENT";
/// What OpenCode itself uses as its key without a login. With it, OpenCode turns off
/// every model of its provider that costs something.
const OPENCODE_FREE_KEY: &str = "public";
/// Claude Code keeps its logins there, also those of plugins and MCP servers, and nothing
/// else. Anthropic does not document it.
const CLAUDE_LOGIN_FOLDER: &str = "CLAUDE_SECURESTORAGE_CONFIG_DIR";
/// Claude Code lists the model in it, also if its own list leaves that model out.
const CLAUDE_NAMED_MODEL: &str = "ANTHROPIC_CUSTOM_MODEL_OPTION";
const CLAUDE_WITHOUT_USAGE_DATA: [(&str, &str); 2] =
    [("DISABLE_TELEMETRY", "1"), ("DISABLE_ERROR_REPORTING", "1")];
const PORT_VARIABLE: &str = "MYCELIUM_RUNTIME_PORT";
const PORT_SCRIPT_VARIABLE: &str = "BUN_INSPECT_PRELOAD";

/// A program, its arguments and its environment.
type Launched = (OsString, Vec<OsString>, BTreeMap<OsString, OsString>);

/// Changes the environment of an agent before it starts.
pub(crate) fn set_environment(spec: &Spec, environment: &mut BTreeMap<OsString, OsString>) {
    let model = spec.model.as_ref().map_or("", ModelId::as_str);
    let provider = spec.provider.as_ref();
    if spec.harness == Harness::ClaudeCode && provider.is_some() {
        environment.retain(|name, _| !picks_claudes_provider(name));
    }

    use_places(
        spec.harness,
        spec.login.as_deref(),
        spec.shared_login.as_deref(),
        spec.port,
        environment,
    );

    keep_usage_data_back(spec, environment);

    keep_keys_back(spec, environment);

    let settings = chosen(spec);
    let home = variable(environment, "HOME").map(PathBuf::from);
    let mut set = |name: &str, value: String| environment.insert(name.into(), value.into());
    match spec.harness {
        Harness::ClaudeCode => {
            for (name, value) in claude_variables(spec, &settings) {
                set(&name, value);
            }

            if let Some(provider) = provider {
                set("ANTHROPIC_AUTH_TOKEN", provider.key.0.clone());
            }
        }
        Harness::Codex => {
            let mut config = codex_config(spec, &settings);

            if let Some(provider) = provider {
                config["model"] = json!(model);
                config["model_provider"] = json!(PROVIDER);
                config["model_providers"] = json!({ PROVIDER: {
                    "name": "Runtime",
                    "base_url": versioned(provider),
                    "env_key": KEY_VARIABLE,
                    "wire_api": "responses",
                }});
                set("MODEL_PROVIDER", PROVIDER.to_owned());
                set(KEY_VARIABLE, provider.key.0.clone());
            }

            set("CODEX_CONFIG", config.to_string());
        }
        Harness::OpenCode => {
            let mut config = opencode_config(spec, &settings);
            let own = config["instructions"].as_array().cloned();
            let own = own.unwrap_or_default();
            let folder = Path::new(&spec.folder);
            let home = home.as_deref();
            let instructions = if settings.folder_settings == Some(false) {
                for name in WITHOUT_PROJECT {
                    set(name, "1".to_owned());
                }

                opencode_folder::instructions(folder, home, &own)
            } else {
                opencode_folder::added_instructions(folder, home, &own)
            };
            if !instructions.is_empty() {
                config["instructions"] = json!(instructions);
            }

            if settings.updates == Some(Updates::Off) {
                set(OPENCODE_NO_UPDATES, "1".to_owned());
            }

            if let Some(provider) = provider {
                let name = opencode_name(model);
                config["enabled_providers"] = json!([PROVIDER]);
                config["model"] = json!(name);
                config["small_model"] = json!(name);
                config["provider"] = json!({ PROVIDER: {
                    "npm": match provider.format {
                        ApiFormat::AnthropicMessages => "@ai-sdk/anthropic",
                        ApiFormat::OpenaiResponses => "@ai-sdk/openai",
                        ApiFormat::OpenaiChatCompletions => "@ai-sdk/openai-compatible",
                    },
                    "name": "Runtime",
                    "options": {
                        "baseURL": versioned(provider),
                        "apiKey": format!("{{env:{KEY_VARIABLE}}}"),
                    },
                    "models": { model: { "name": model } },
                }});
                set(KEY_VARIABLE, provider.key.0.clone());
            }

            if spec.only_free_models {
                offer_only_free_models(spec, &mut config);
            }

            let limit = tool_limit(spec.harness);
            for server in spec.mcp_servers.iter().filter_map(server_name) {
                config["mcp"][server] = json!({
                    "type": "local",
                    "command": ["true"],
                    "enabled": false,
                    "timeout": limit.as_millis(),
                });
            }

            set(OPENCODE_CONFIG, config.to_string());
        }
        Harness::Vibe => {
            for (name, value) in vibe_variables(spec, &settings) {
                set(&name, value);
            }

            if let Some(provider) = provider {
                let (style, address) = match provider.format {
                    ApiFormat::AnthropicMessages => ("anthropic", provider.address.clone()),
                    ApiFormat::OpenaiResponses => ("openai-responses", versioned(provider)),
                    ApiFormat::OpenaiChatCompletions => ("openai", versioned(provider)),
                };
                let providers = json!([{
                    "name": PROVIDER,
                    "api_base": address,
                    "api_key_env_var": KEY_VARIABLE,
                    "api_style": style,
                    "backend": "generic",
                }]);
                let models = json!([{
                    "name": model,
                    "provider": PROVIDER,
                    "alias": model,
                    "supports_images": true,
                }]);
                set("VIBE_ALLOWED_MODELS", json!([model]).to_string());
                set("VIBE_PROVIDERS", providers.to_string());
                set("VIBE_MODELS", models.to_string());
                set("VIBE_ACTIVE_MODEL", model.to_owned());
                let features = ["title", "smart_approve", "prompt_suggestion"];
                let utility: BTreeMap<_, _> = features.map(|it| (it, model)).into();
                set("VIBE_UTILITY_MODELS", json!(utility).to_string());
                set(KEY_VARIABLE, provider.key.0.clone());
            }
        }
        Harness::Mock => {}
    }
}

const PAST_PROXIES: &str = "NO_PROXY";

/// Adds the variables of an app and those of Git. Refuses one of the app that Runtime or the
/// login decides.
pub(crate) fn give_environment(
    spec: &Spec,
    environment: &mut BTreeMap<OsString, OsString>,
) -> Result<(), VariableError> {
    let harness = HarnessId::new(spec.harness.id());
    for (name, value) in &spec.environment {
        if name.is_empty() || name.contains(['=', '\0']) {
            return Err(VariableError::Name(name.clone()));
        }

        if value.contains('\0') {
            return Err(VariableError::Value(name.clone()));
        }

        let is_key = spec.only_free_models && name.to_ascii_uppercase().ends_with("_API_KEY");
        if is_key || is_refused_for(&harness, name) {
            return Err(VariableError::Reserved(name.clone()));
        }
    }

    for (name, value) in spec.environment.iter().chain(&spec.git) {
        let name = if spec.wrapper.is_empty() || name.eq_ignore_ascii_case(PAST_PROXIES) {
            name.clone()
        } else {
            format!("{GIVEN_PREFIX}{name}")
        };
        environment.insert(name.into(), value.into());
    }

    Ok(())
}

/// What starts the agent's program: the first program with its arguments.
pub(crate) fn command<'a>(
    wrapper: &[OsString],
    program: &Path,
    arguments: impl IntoIterator<Item = &'a str>,
) -> (OsString, Vec<OsString>) {
    let own = [program.as_os_str().to_owned()].into_iter();
    let own = own.chain(arguments.into_iter().map(Into::into));
    let mut command = wrapper.iter().cloned().chain(own);
    (command.next().unwrap_or_default(), command.collect())
}

/// How to run the agent's program for something other than a chat, with the login,
/// wrapper and port of the spec.
pub(crate) fn launch(spec: &Spec, program: &Path, arguments: &[&str]) -> io::Result<Launched> {
    let mut environment = env::vars_os().collect();
    use_places(
        spec.harness,
        spec.login.as_deref(),
        spec.shared_login.as_deref(),
        spec.port,
        &mut environment,
    );
    keep_usage_data_back(spec, &mut environment);
    keep_keys_back(spec, &mut environment);
    if spec.harness == Harness::OpenCode {
        let mut config = opencode_apart_from_others();
        if spec.only_free_models {
            offer_only_free_models(spec, &mut config);
        }

        environment.insert(OPENCODE_CONFIG.into(), config.to_string().into());
        environment.extend(WITHOUT_PROJECT.map(|name| (name.into(), "1".into())));
    }

    if spec.is_wrapped() {
        make_places(spec.harness, spec.port, &environment)?;
    }

    let is_codex_command = spec.harness == Harness::Codex && arguments.first() == Some(&"cli");
    let switches: &[&str] = if is_codex_command && !sends_usage_data(spec) {
        &CODEX_COMMAND_WITHOUT_USAGE_DATA
    } else {
        &[]
    };
    let arguments = arguments.iter().chain(switches).copied();
    let (program, arguments) = command(&spec.wrapper, program, arguments);
    Ok((program, arguments, environment))
}

/// Makes an agent use the login in a folder, and none that the environment holds.
/// With a port, OpenCode listens there and keeps its cache with its login: it runs
/// programs from its cache, which chats outside the sandbox must not share.
pub(crate) fn use_places(
    harness: Harness,
    login: Option<&Path>,
    shared_login: Option<&Path>,
    port: Option<u16>,
    environment: &mut BTreeMap<OsString, OsString>,
) {
    if let Some(login) = login {
        environment.retain(|name, _| !picks_a_login(harness, name));
        let variables = harness.login_variables(login).into_iter();
        environment.extend(variables.map(|(name, value)| (name.into(), value)));
    }

    if let Some(login) = shared_login {
        environment.insert(CLAUDE_LOGIN_FOLDER.into(), login.into());
    }

    if harness == Harness::OpenCode
        && let Some(port) = port
    {
        let folder = own_folder(harness, environment).unwrap_or_default();
        let cache = folder.join("cache");
        let script = port_script(environment).unwrap_or_default();
        environment.insert("XDG_CACHE_HOME".into(), cache.into());
        environment.insert(PORT_SCRIPT_VARIABLE.into(), script.into());
        environment.insert(PORT_VARIABLE.into(), port.to_string().into());
    }
}

/// Makes what a sandbox has to open, because it can only open what exists.
pub(crate) fn make_places(
    harness: Harness,
    port: Option<u16>,
    environment: &BTreeMap<OsString, OsString>,
) -> io::Result<()> {
    Places::of(harness, environment).make_folders()?;
    if harness == Harness::OpenCode && port.is_some() {
        write_port_script(environment)?;
    }

    Ok(())
}

/// OpenCode 2 has no option for the port of its server. It is a Bun program, and Bun
/// runs this script first, which gives the first server of a process our port.
fn write_port_script(environment: &BTreeMap<OsString, OsString>) -> io::Result<()> {
    let Some(script) = port_script(environment) else {
        return Ok(());
    };
    let folder = script.parent().unwrap_or(&script);
    let mut file = NamedTempFile::new_in(folder)?;
    file.write_all(include_bytes!("choose_port.js"))?;
    file.persist(&script)?;
    Ok(())
}

fn port_script(environment: &BTreeMap<OsString, OsString>) -> Option<PathBuf> {
    let folder = own_folder(Harness::OpenCode, environment)?;
    Some(folder.join("opencode/choose-port.js"))
}

/// The model of a spec as the agent's own list of models names it.
pub(crate) fn listed_model(spec: &Spec) -> Option<String> {
    let model = spec.model.as_ref()?.as_str();
    Some(match spec.harness {
        Harness::ClaudeCode if spec.provider.is_some() => CLAUDE_DEFAULT.to_owned(),
        Harness::OpenCode if spec.provider.is_some() => opencode_name(model),
        _ => model.to_owned(),
    })
}

/// Whether changing an option could take the agent away from the spec's provider.
pub(crate) fn can_leave_provider(
    spec: &Spec,
    option: &str,
    category: Option<&SessionConfigOptionCategory>,
) -> bool {
    let is_vibe_profile = spec.harness == Harness::Vibe && option == "agent";
    let is_model = category == Some(&SessionConfigOptionCategory::Model);
    spec.provider.is_some() && (is_model || is_vibe_profile)
}

/// What goes with the request that opens a session.
pub(crate) fn session_meta(spec: &Spec) -> Option<Meta> {
    if spec.harness == Harness::Mock {
        let text = chosen(spec).extra_instructions?;

        return Some(Meta::from_iter([("instructions".to_owned(), json!(text))]));
    }

    if spec.harness != Harness::ClaudeCode {
        return None;
    }

    let chosen = chosen(spec);
    let mut options = json!({
        "settings": claude_settings(spec, &chosen),
        "disallowedTools": claude_tools_without(&chosen),
    });
    if chosen.folder_settings == Some(false) {
        options["settingSources"] = json!(["user"]);
    }

    let mut texts = Vec::new();
    if reads_only_instructions(&chosen) {
        options["additionalDirectories"] = json!([spec.folder]);
        texts.extend(agents_file(Path::new(&spec.folder)));
    }

    texts.extend(chosen.extra_instructions);
    let options = json!({ "options": options });
    let mut meta = Meta::from_iter([("claudeCode".to_owned(), options)]);
    if !texts.is_empty() {
        let text = texts.join("\n\n");
        meta.insert("systemPrompt".to_owned(), json!({ "append": text }));
    }

    Some(meta)
}

/// Claude Code ignores the instructions of a folder whose settings it does not load,
/// unless the folder is also given as an added one.
fn reads_only_instructions(chosen: &MainSettings) -> bool {
    chosen.folder_instructions == Some(true) && chosen.folder_settings == Some(false)
}

/// The `AGENTS.md` of a folder without a `CLAUDE.md`, which Claude Code does not read in
/// an added folder. The sandbox does not cover this read, so no link is followed.
fn agents_file(folder: &Path) -> Option<String> {
    let has_own = ["CLAUDE.md", ".claude/CLAUDE.md"];
    if has_own.iter().any(|name| folder.join(name).exists()) {
        return None;
    }

    let text = read_plain(&folder.join("AGENTS.md"), LONGEST_INSTRUCTIONS);
    text.ok().filter(|text| !text.trim().is_empty())
}

/// Claude Code compares these with real paths, and also reads the files of the folders
/// above. The `.claude` folder above can be the person's own, so it is left alone.
fn instruction_files(folder: &str) -> Vec<String> {
    let real = Path::new(folder).canonicalize();
    let folder = real.unwrap_or_else(|_| folder.into());
    let names = ["CLAUDE.md", "CLAUDE.local.md", "AGENTS.md"];
    let inside = names.iter().chain(&[".claude/rules/**"]);
    let place = |folder: &Path| without_patterns(folder.to_string_lossy().trim_end_matches('/'));
    let here = place(&folder);
    let mut files: Vec<_> = inside.map(|name| format!("{here}/**/{name}")).collect();
    for above in folder.ancestors().skip(1) {
        let above = place(above);
        files.extend(names.map(|name| format!("{above}/{name}")));
    }

    files
}

fn claude_settings(spec: &Spec, chosen: &MainSettings) -> Map<String, Value> {
    let mut settings = own(spec);
    let mut set = |name: &str, value: Value| settings.insert(name.to_owned(), value);
    set("env", json!(claude_variables(spec, chosen)));
    set("crossSessionInbound", json!("refuse"));
    let compacts_itself = chosen.compaction == Some(Compaction::Harness);
    let compacts_when_idle = compacts_itself && chosen.compact_when_idle == Some(true);
    set("autoCompactEnabled", json!(compacts_itself));
    set("idleCompaction", json!(compacts_when_idle));
    let highest = chosen.highest_effort.as_deref();
    for (name, value) in [
        (
            "bashOutputMaxChars",
            json!(chosen.longest_output_characters),
        ),
        (
            "maxEffortLevel",
            json!(highest.filter(|effort| EFFORTS.contains(effort))),
        ),
        ("showThinkingSummaries", json!(chosen.show_reasoning)),
        ("fastMode", json!(chosen.fast_mode)),
        ("language", json!(chosen.reply_language)),
        ("autoMemoryEnabled", json!(chosen.memory)),
        ("disableAllHooks", json!(chosen.hooks.map(|is_on| !is_on))),
    ] {
        if !value.is_null() {
            set(name, value);
        }
    }

    if chosen.subagents == Some(false) {
        set("disableWorkflows", json!(true));
    }

    if spec.is_wrapped() {
        set("disableClaudeAiConnectors", json!(true));
        set("autoUploadSessions", json!(false));
    }

    if chosen.credit_in_commits == Some(false) {
        set("attribution", json!(false));
    }

    if chosen.folder_instructions == Some(false) {
        set("claudeMdExcludes", json!(instruction_files(&spec.folder)));
    }

    if let Some(days) = chosen.delete_files_after_days
        && spec.login.is_some()
    {
        set("cleanupPeriodDays", json!(days.max(1)));
    }

    settings
}

fn claude_tools_without(chosen: &MainSettings) -> Vec<&'static str> {
    let groups: [(Option<bool>, &[&str]); 7] = [
        (chosen.file_tools, &CLAUDE_FILE_TOOLS),
        (chosen.command_tool, &CLAUDE_COMMAND_TOOLS),
        (chosen.web_search, &["WebSearch"]),
        (chosen.web_fetch, &["WebFetch"]),
        (chosen.subagents, &["Agent", "Task"]),
        (chosen.questions, &["AskUserQuestion"]),
        (chosen.skills, &["Skill"]),
    ];
    let off = groups.iter().filter(|(is_on, _)| *is_on == Some(false));
    off.flat_map(|(_, tools)| tools.iter().copied()).collect()
}

/// What Runtime decides for Claude Code with a variable. It has to be in the settings too,
/// where it outranks the settings of the person and of the chat's folder: those outrank the
/// environment. What is not here, such as a key or an address that a command wrote into such
/// a file, they can still set. Settings can be on a command line, so no key is among these.
fn claude_variables(spec: &Spec, chosen: &MainSettings) -> BTreeMap<String, String> {
    let mut variables = BTreeMap::new();
    let mut set = |name: &str, value: String| variables.insert(name.to_owned(), value);
    set("CLAUDE_CODE_DISABLE_CRON", "1".to_owned());
    if let Some(login) = &spec.shared_login {
        set(CLAUDE_LOGIN_FOLDER, login.display().to_string());
    }

    if !sends_usage_data(spec) {
        for (name, value) in CLAUDE_WITHOUT_USAGE_DATA {
            set(name, value.to_owned());
        }
    }

    if !spec.mcp_servers.is_empty() {
        let limit = tool_limit(spec.harness).as_millis();
        set("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", limit.to_string());
    }

    if reads_only_instructions(chosen) {
        set(CLAUDE_READS_ADDED_FOLDERS, "1".to_owned());
    }

    if let Some(at) = own_limit(chosen) {
        let percent = whole_percent(at).to_string();
        set("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE", percent);
    }

    if let Some(seconds) = chosen.longest_command_seconds {
        let usual = seconds.min(USUAL_COMMAND_SECONDS);
        set("BASH_MAX_TIMEOUT_MS", format!("{seconds}000"));
        set("BASH_DEFAULT_TIMEOUT_MS", format!("{usual}000"));
    }

    if let Some(most) = chosen.most_subagents {
        set("CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS", most.to_string());
    }

    if chosen.background_commands == Some(false) {
        set("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1".to_owned());
    }

    if chosen.updates == Some(Updates::Off) {
        set(CLAUDE_NO_UPDATES, "1".to_owned());
    }

    if let Some(model) = hidden_model(spec) {
        set(CLAUDE_NAMED_MODEL, model.to_owned());
    }

    if let Some(provider) = &spec.provider {
        let model = spec.model.as_ref().map_or("", ModelId::as_str);
        set("ANTHROPIC_BASE_URL", provider.address.clone());
        set("ANTHROPIC_MODEL", model.to_owned());
        set("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST", "1".to_owned());
        for tier in ["OPUS", "SONNET", "HAIKU", "FABLE"] {
            set(&format!("ANTHROPIC_DEFAULT_{tier}_MODEL"), model.to_owned());
        }
    }

    variables
}

fn sends_usage_data(spec: &Spec) -> bool {
    chosen(spec).send_usage_data == Some(true)
}

/// Unless a person chose otherwise. It holds for every run of an agent's program, also one
/// that gets no other setting.
fn keep_usage_data_back(spec: &Spec, environment: &mut BTreeMap<OsString, OsString>) {
    if !sends_usage_data(spec) {
        turn_usage_data_off(spec.harness, environment);
    }
}

pub(crate) fn turn_usage_data_off(
    harness: Harness,
    environment: &mut BTreeMap<OsString, OsString>,
) {
    let variables: &[(&str, &str)] = match harness {
        Harness::ClaudeCode => &CLAUDE_WITHOUT_USAGE_DATA,
        Harness::Codex => &[(
            "CODEX_CONFIG",
            r#"{"analytics":{"enabled":false},"feedback":{"enabled":false}}"#,
        )],
        Harness::Vibe => &[("VIBE_ENABLE_TELEMETRY", "false")],
        Harness::OpenCode | Harness::Mock => &[],
    };
    environment.extend(
        variables
            .iter()
            .map(|(name, value)| (name.into(), value.into())),
    );
}

/// Free models need no key, so an agent that uses them sees none.
fn keep_keys_back(spec: &Spec, environment: &mut BTreeMap<OsString, OsString>) {
    if spec.only_free_models {
        environment.retain(|name, _| {
            let name = name.to_string_lossy();
            !name.ends_with("_API_KEY") && name != "OPENCODE_DISABLE_FREE_MODELS"
        });
    }
}

/// Settings that keep OpenCode from running prompts and commands on a timer, and from
/// reaching the sessions of other chats. Any OpenCode with the same database can run what
/// another chat left there, so every start needs them.
pub(crate) fn opencode_apart_from_others() -> Value {
    let mut config = json!({ "automations": false, "policies": [] });
    deny_opencode(
        &mut config,
        &[
            "opencode_api",
            "opencode_session_interrupt",
            "opencode_session_move",
            "opencode_session_prompt",
        ],
    );
    config
}

/// An agent file can allow again what `permission` denies, but not what `policies` denies.
/// OpenCode 1 only knows the first, and OpenCode 2 has new names for two of the tools.
fn deny_opencode(config: &mut Value, tools: &[&str]) {
    for &tool in tools {
        config["permission"][tool] = json!("deny");
        let name = match tool {
            "bash" => "shell",
            "task" => "subagent",
            _ => tool,
        };
        let resource = format!("{name}:*");
        let policy = json!({ "action": "tool.use", "resource": resource, "effect": "deny" });
        if let Some(policies) = config["policies"].as_array_mut() {
            policies.push(policy);
        }
    }
}

fn offer_only_free_models(spec: &Spec, config: &mut Value) {
    config["enabled_providers"] = json!([providers::OPENCODE.id]);
    config["disabled_providers"] = json!([]);
    config["provider"] =
        json!({ providers::OPENCODE.id: { "options": { "apiKey": OPENCODE_FREE_KEY } } });
    if let Some(model) = &spec.model {
        config["model"] = json!(model);
        config["small_model"] = json!(model);
    }
}

/// A chosen model that Claude Code may leave out of its list, because it sends no usage
/// data. A short name such as `opus` is always in the list.
fn hidden_model(spec: &Spec) -> Option<&str> {
    let model = spec.model.as_ref()?.as_str();
    let is_hidden =
        spec.provider.is_none() && !sends_usage_data(spec) && model.starts_with("claude-");
    is_hidden.then_some(model)
}

/// Codex adds them to its own instructions. Claude Code gets them with its options.
pub(crate) fn system_prompt(spec: &Spec) -> Option<SystemPrompt> {
    if spec.harness != Harness::Codex {
        return None;
    }

    let text = chosen(spec).extra_instructions?;
    Some(SystemPrompt::new(vec![text.into()]))
}

/// For the agents that take instructions in no other way than with the first prompt.
pub(crate) fn prompt_instructions(spec: &Spec) -> Option<String> {
    match spec.harness {
        Harness::Vibe | Harness::OpenCode => chosen(spec).extra_instructions,
        Harness::ClaudeCode | Harness::Codex | Harness::Mock => None,
    }
}

fn codex_config(spec: &Spec, chosen: &MainSettings) -> Value {
    let mut config = Value::Object(own(spec));
    let limit = own_limit(chosen).map_or(100, whole_percent);
    config["model_post_turn_compact_threshold_percent"] = json!(limit);
    config["features"]["goals"] = json!(false);
    if let Some(text) = &chosen.compaction_instructions {
        config["compact_prompt"] = json!(text);
    }

    if let Some(characters) = chosen.longest_output_characters {
        config["tool_output_token_limit"] = json!(characters / CODEX_CHARACTERS_PER_TOKEN);
    }

    if let Some(is_shown) = chosen.show_reasoning {
        let summary = if is_shown { "auto" } else { "none" };
        config["model_reasoning_summary"] = json!(summary);
    }

    if let Some(is_fast) = chosen.fast_mode {
        config["service_tier"] = json!(if is_fast { "priority" } else { "default" });
    }

    if chosen.web_search == Some(false) {
        config["web_search"] = json!("disabled");
    }

    if chosen.folder_instructions == Some(false) {
        config["project_doc_max_bytes"] = json!(0);
    }

    if chosen.questions == Some(false) {
        config["tools"]["experimental_request_user_input"]["enabled"] = json!(false);
    }

    if chosen.skills == Some(false) {
        config["skills"]["include_instructions"] = json!(false);
    }

    if let Some(most) = chosen.most_subagents {
        config["agents"]["max_concurrent_threads_per_session"] = json!(most);
    }

    if chosen.subagents == Some(false) {
        config["agents"]["enabled"] = json!(false);
        config["features"]["multi_agent_v2"] = json!(false);
    }

    for (is_on, feature) in [
        (chosen.memory, "memories"),
        (chosen.plugins, "plugins"),
        (chosen.hooks, "hooks"),
    ] {
        if let Some(is_on) = is_on {
            config["features"][feature] = json!(is_on);
        }
    }

    if chosen.command_tool == Some(false) {
        config["features"]["shell_tool"] = json!(false);
    }

    if chosen.send_usage_data == Some(false) {
        config["analytics"]["enabled"] = json!(false);
        config["feedback"]["enabled"] = json!(false);
    }

    if chosen.background_commands == Some(false) {
        config["features"]["unified_exec"] = json!(false);
    }

    config
}

fn opencode_config(spec: &Spec, chosen: &MainSettings) -> Value {
    let mut config = opencode_apart_from_others();
    for (name, value) in own(spec) {
        config[name] = value;
    }

    if let Some(compaction) = chosen.compaction {
        config["compaction"]["auto"] = json!(compaction == Compaction::Harness);
    }

    if let Some(characters) = chosen.longest_output_characters {
        config["tool_output"]["max_bytes"] = json!(characters);
    }

    let groups: [(Option<bool>, &[&str]); 7] = [
        (chosen.file_tools, &["read", "edit", "glob", "grep"]),
        (chosen.command_tool, &["bash"]),
        (chosen.web_search, &["websearch"]),
        (chosen.web_fetch, &["webfetch"]),
        (chosen.subagents, &["task"]),
        (chosen.questions, &["question"]),
        (chosen.skills, &["skill"]),
    ];
    let off = groups.iter().filter(|(is_on, _)| *is_on == Some(false));
    for (_, tools) in off {
        deny_opencode(&mut config, tools);
    }

    config
}

fn vibe_variables(spec: &Spec, chosen: &MainSettings) -> Vec<(String, String)> {
    let longest_seconds = chosen.longest_command_seconds;
    let usual_seconds = longest_seconds.map(|seconds| seconds.min(USUAL_COMMAND_SECONDS));
    let mut settings = own(spec);
    let mut set = |name: &str, value: Value| settings.insert(name.to_owned(), value);
    for (name, value) in [
        (
            "enable_background_processes",
            json!(chosen.background_commands),
        ),
        ("enable_subagents", json!(chosen.subagents)),
        ("max_concurrent_subagents", json!(chosen.most_subagents)),
        ("include_commit_signature", json!(chosen.credit_in_commits)),
        ("enable_telemetry", json!(chosen.send_usage_data)),
        (
            "tools__bash__max_output_bytes",
            json!(chosen.longest_output_characters),
        ),
        ("tools__bash__max_timeout_seconds", json!(longest_seconds)),
        ("tools__bash__default_timeout", json!(usual_seconds)),
    ] {
        if !value.is_null() {
            set(name, value);
        }
    }

    let groups: [(Option<bool>, &[&str]); 5] = [
        (
            chosen.file_tools,
            &["read_file", "write_file", "edit", "grep"],
        ),
        (chosen.command_tool, &["bash"]),
        (chosen.web_search, &["web_search"]),
        (chosen.web_fetch, &["web_fetch"]),
        (chosen.questions, &["ask_user_question"]),
    ];
    let off = groups.iter().filter(|(is_on, _)| *is_on == Some(false));
    let off = off.flat_map(|(_, tools)| tools.iter());
    let off: Vec<_> = off.chain(&VIBE_TURN_TOOLS).collect();
    set("disabled_tools", json!(off));

    if chosen.skills == Some(false) {
        set("enabled_skills", json!([]));
        set("disabled_skills", json!(["*"]));
    }

    let variables = settings.into_iter().map(|(name, value)| {
        let text = match value {
            Value::String(text) => text,
            value => value.to_string(),
        };
        (format!("VIBE_{}", name.to_uppercase()), text)
    });
    variables.collect()
}

/// How full the context gets before the agent shortens the chat itself.
fn own_limit(chosen: &MainSettings) -> Option<Percent> {
    let is_own = chosen.compaction == Some(Compaction::Harness);
    chosen.compact_at.filter(|_| is_own)
}

fn whole_percent(percent: Percent) -> u32 {
    (percent.0 / 100).clamp(1, 100)
}

/// A folder's name for a list of patterns, where it stands only for itself.
fn without_patterns(folder: &str) -> String {
    let mut plain = String::new();
    for character in folder.chars() {
        if "\\*?[]{}()!+@|".contains(character) {
            plain.push('\\');
        }

        plain.push(character);
    }

    plain
}

/// How long an agent has to wait for a tool that asks a person first.
fn tool_limit(harness: Harness) -> Duration {
    harness.answer_within() + TOOL_TIME
}

/// OpenCode 1 gives up on a tool after one minute. ACP cannot change that, but the
/// limit in the settings for a server of the same name counts.
fn server_name(server: &McpServer) -> Option<&str> {
    match server {
        McpServer::Http(server) => Some(&server.name),
        McpServer::Stdio(server) => Some(&server.name),
        _ => None,
    }
}

fn opencode_name(model: &str) -> String {
    format!("{PROVIDER}/{model}")
}

fn picks_claudes_provider(variable: &OsStr) -> bool {
    let name = variable.to_string_lossy();
    let is_prefixed = ["ANTHROPIC_", "CLAUDE_CODE_USE_"]
        .iter()
        .any(|prefix| name.starts_with(prefix));
    is_prefixed || ["CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_SUBAGENT_MODEL"].contains(&&*name)
}

fn picks_a_login(harness: Harness, variable: &OsStr) -> bool {
    let names: &[&str] = match harness {
        Harness::ClaudeCode => &[
            "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
            CLAUDE_LOGIN_FOLDER,
        ],
        Harness::Codex => &[
            "CODEX_ACCESS_TOKEN",
            "CODEX_API_KEY",
            "CODEX_SQLITE_HOME",
            "OPENAI_API_KEY",
        ],
        Harness::OpenCode => &[
            "OPENCODE_API_KEY",
            "OPENCODE_AUTH_CONTENT",
            "OPENCODE_CONSOLE_TOKEN",
            "OPENCODE_DB",
        ],
        Harness::Vibe => &["MISTRAL_API_KEY"],
        Harness::Mock => &[],
    };
    let is_claudes = harness == Harness::ClaudeCode && picks_claudes_provider(variable);
    is_claudes || names.iter().any(|name| variable == *name)
}

fn versioned(provider: &Provider) -> String {
    format!("{}/v1", provider.address)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use agent_client_protocol::v2::schema::McpServerStdio;
    use runtime_protocol::raw::RawJson;

    use super::*;
    use crate::spec::{Key, Start};

    fn on_a_provider(harness: Harness, format: ApiFormat) -> Spec {
        Spec {
            harness,
            program: None,
            wrapper: Vec::new(),
            port: None,
            login: None,
            hidden_login: None,
            shared_login: None,
            only_free_models: false,
            provider: Some(Provider {
                format,
                address: "http://127.0.0.1:4100".to_owned(),
                key: Key("chat-pass".to_owned()),
            }),
            web_search: false,
            model: Some(ModelId::new("acme-large")),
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

    fn environment(pairs: &[(&str, &str)]) -> BTreeMap<OsString, OsString> {
        let owned = pairs
            .iter()
            .map(|(name, value)| (name.into(), value.into()));
        owned.collect()
    }

    #[test]
    fn claude_code_inherits_no_other_provider_login_or_model() {
        let inherited = [
            ("ANTHROPIC_API_KEY", "other"),
            ("ANTHROPIC_BASE_URL", "other"),
            ("ANTHROPIC_CUSTOM_HEADERS", "other"),
            ("CLAUDE_CODE_USE_BEDROCK", "other"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "other"),
            ("CLAUDE_CODE_SUBAGENT_MODEL", "other"),
            ("PATH", "/bin"),
        ];
        let mut environment = environment(&inherited);
        let spec = on_a_provider(Harness::ClaudeCode, ApiFormat::AnthropicMessages);
        set_environment(&spec, &mut environment);

        assert!(!environment.values().any(|value| value == "other"));
        assert_eq!(environment[OsStr::new("PATH")], "/bin");
        assert_eq!(environment[OsStr::new("ANTHROPIC_AUTH_TOKEN")], "chat-pass");
        let changed = environment.keys().filter(|name| *name != "PATH");
        assert!(changed.eq(spec.variables().iter().map(OsStr::new)));
    }

    #[test]
    fn an_app_gives_no_variable_that_runtime_sets() {
        for harness in Harness::ALL {
            for settings in [all_off(), MainSettings::default()] {
                for has_provider in [true, false] {
                    let mut spec = on_a_provider(harness, ApiFormat::AnthropicMessages);
                    spec.provider = spec.provider.filter(|_| has_provider);
                    spec.settings.main = settings.clone();
                    spec.login = Some("/accounts/willow".into());
                    spec.port = Some(4200);
                    let server = McpServerStdio::new("tools", "/bin/tools");
                    spec.mcp_servers = vec![McpServer::Stdio(server)];
                    for name in spec.variables() {
                        let refused = VariableError::Reserved(name.clone());
                        spec.environment = [(name, "harbour".to_owned())].into();
                        let given = give_environment(&spec, &mut BTreeMap::new());
                        assert_eq!(given, Err(refused));
                    }
                }
            }
        }
    }

    #[test]
    fn an_app_gives_what_a_program_can_hold_and_no_key_beside_free_models() {
        let mut spec = on_its_own_login(Harness::OpenCode);
        let mut give = |only_free_models, name: &str, value: &str| {
            spec.only_free_models = only_free_models;
            spec.environment = [(name.to_owned(), value.to_owned())].into();
            give_environment(&spec, &mut BTreeMap::new())
        };
        let key = "GROQ_API_KEY".to_owned();
        assert_eq!(give(false, &key, "harbour"), Ok(()));
        let refused = VariableError::Reserved(key.clone());
        assert_eq!(give(true, &key, "harbour"), Err(refused));
        let refused = VariableError::Value("TOKEN".to_owned());
        assert_eq!(give(false, "TOKEN", "a\0b"), Err(refused));
    }

    #[test]
    fn a_wrapper_gets_what_goes_past_proxies_in_place_of_the_machines_own() {
        let mut spec = on_its_own_login(Harness::ClaudeCode);
        spec.wrapper = vec!["/bin/sandbox".into()];
        let git = [("GIT_CONFIG_COUNT", "1"), ("NO_PROXY", "localhost")];
        spec.git = git
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into();
        let mut given = environment(&[("NO_PROXY", "localhost,git.example.com")]);
        give_environment(&spec, &mut given).unwrap();
        let count = format!("{GIVEN_PREFIX}GIT_CONFIG_COUNT");
        let expected = environment(&[("NO_PROXY", "localhost"), (&count, "1")]);
        assert_eq!(given, expected);
    }

    #[test]
    fn an_agent_on_its_own_login_keeps_its_environment() {
        let inherited = [("ANTHROPIC_API_KEY", "own"), ("VIBE_ACTIVE_MODEL", "own")];
        for harness in Harness::ALL {
            let mut spec = on_a_provider(harness, ApiFormat::AnthropicMessages);
            spec.provider = None;
            let mut changed = environment(&inherited);
            set_environment(&spec, &mut changed);
            assert!(
                inherited
                    .iter()
                    .all(|(name, _)| changed[OsStr::new(name)] == "own")
            );
        }
    }

    fn on_its_own_login(harness: Harness) -> Spec {
        let mut spec = on_a_provider(harness, ApiFormat::AnthropicMessages);
        spec.provider = None;
        spec.web_search = true;
        spec
    }

    fn all_off() -> MainSettings {
        serde_json::from_value(json!({
            "compaction": "off", "compact_when_idle": false, "show_reasoning": false,
            "file_tools": false, "command_tool": false, "background_commands": false,
            "web_search": false, "web_fetch": false, "subagents": false, "questions": false,
            "folder_instructions": false, "memory": false, "skills": false, "plugins": false,
            "hooks": false, "credit_in_commits": false, "updates": "off",
            "send_usage_data": false,
        }))
        .unwrap()
    }

    fn given(spec: &Spec) -> BTreeMap<String, String> {
        let mut environment = environment(&[]);
        set_environment(spec, &mut environment);
        let text = |it: OsString| it.into_string().unwrap();
        let pairs = environment.into_iter();
        pairs
            .map(|(name, value)| (text(name), text(value)))
            .collect()
    }

    fn json_in(spec: &Spec, variable: &str) -> Value {
        serde_json::from_str(&given(spec)[variable]).unwrap()
    }

    fn claude_options(spec: &Spec) -> Value {
        session_meta(spec).unwrap()["claudeCode"]["options"].clone()
    }

    #[test]
    fn a_sandboxed_claude_code_uses_no_connectors_and_uploads_no_sessions() {
        let mut spec = on_its_own_login(Harness::ClaudeCode);
        let settings = |spec: &Spec| {
            let options = claude_options(spec);
            let settings = &options["settings"];
            ["disableClaudeAiConnectors", "autoUploadSessions"].map(|name| settings[name].clone())
        };
        assert_eq!(settings(&spec), [Value::Null, Value::Null]);

        spec.wrapper = vec!["sandbox".into()];
        assert_eq!(settings(&spec), [json!(true), json!(false)]);
    }

    #[test]
    fn claude_code_has_an_effort_cap_only_if_a_person_set_one() {
        let mut spec = on_its_own_login(Harness::ClaudeCode);
        let cap = |spec: &Spec| {
            claude_options(spec)["settings"]
                .get("maxEffortLevel")
                .cloned()
        };
        assert_eq!(cap(&spec), None);

        spec.shared_settings.highest_effort = Some("high".to_owned());
        assert_eq!(cap(&spec), Some(json!("high")));

        spec.settings.main.highest_effort = Some("low".to_owned());
        assert_eq!(cap(&spec), Some(json!("low")));
    }

    #[test]
    fn claude_code_gets_the_main_settings() {
        let mut spec = on_its_own_login(Harness::ClaudeCode);
        assert_eq!(
            claude_options(&spec),
            json!({
                "disallowedTools": [],
                "settingSources": ["user"],
                "additionalDirectories": [spec.folder],
                "settings": {
                    "autoCompactEnabled": false, "idleCompaction": false,
                    "bashOutputMaxChars": 30_000,
                    "showThinkingSummaries": true, "fastMode": false,
                    "autoMemoryEnabled": false, "disableAllHooks": true,
                    "crossSessionInbound": "refuse",
                    "env": {
                        "BASH_DEFAULT_TIMEOUT_MS": "120000", "BASH_MAX_TIMEOUT_MS": "600000",
                        "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD": "1",
                        "CLAUDE_CODE_DISABLE_CRON": "1",
                        "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS": "4",
                        "DISABLE_ERROR_REPORTING": "1", "DISABLE_TELEMETRY": "1",
                    },
                },
            })
        );

        spec.settings.main = all_off();
        spec.settings.main.folder_settings = Some(true);
        spec.settings.main.highest_effort = Some("none of its own".to_owned());
        spec.settings.main.extra_instructions = Some("Be brief.".to_owned());
        spec.settings.main.delete_files_after_days = Some(7);
        spec.settings.main.longest_command_seconds = Some(60);
        spec.settings.main.reply_language = Some("Welsh".to_owned());
        spec.folder = "/work/a[b]".to_owned();
        assert_eq!(
            claude_options(&spec),
            json!({
                "disallowedTools": [
                    "Read", "Edit", "Write", "NotebookEdit", "Glob", "Grep", "Bash",
                    "PowerShell", "Monitor", "WebSearch", "WebFetch", "Agent", "Task",
                    "AskUserQuestion", "Skill",
                ],
                "settings": {
                    "autoCompactEnabled": false, "idleCompaction": false,
                    "bashOutputMaxChars": 30_000, "showThinkingSummaries": false,
                    "fastMode": false, "language": "Welsh", "autoMemoryEnabled": false,
                    "disableAllHooks": true, "disableWorkflows": true, "attribution": false,
                    "crossSessionInbound": "refuse",
                    "env": {
                        "BASH_DEFAULT_TIMEOUT_MS": "60000", "BASH_MAX_TIMEOUT_MS": "60000",
                        "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": "1",
                        "CLAUDE_CODE_DISABLE_CRON": "1",
                        "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS": "4",
                        "DISABLE_AUTOUPDATER": "1", "DISABLE_ERROR_REPORTING": "1",
                        "DISABLE_TELEMETRY": "1",
                    },
                    "claudeMdExcludes": [
                        "/work/a\\[b\\]/**/CLAUDE.md",
                        "/work/a\\[b\\]/**/CLAUDE.local.md",
                        "/work/a\\[b\\]/**/AGENTS.md",
                        "/work/a\\[b\\]/**/.claude/rules/**",
                        "/work/CLAUDE.md", "/work/CLAUDE.local.md", "/work/AGENTS.md",
                        "/CLAUDE.md", "/CLAUDE.local.md", "/AGENTS.md",
                    ],
                },
            })
        );
        let meta = session_meta(&spec).unwrap();
        assert_eq!(meta["systemPrompt"], json!({ "append": "Be brief." }));
    }

    #[test]
    fn no_settings_file_outranks_a_variable_of_claude_code_and_no_key_is_in_the_settings() {
        for settings in [all_off(), MainSettings::default()] {
            for has_provider in [true, false] {
                let mut spec = on_a_provider(Harness::ClaudeCode, ApiFormat::AnthropicMessages);
                spec.provider = spec.provider.filter(|_| has_provider);
                spec.settings.main = settings.clone();
                spec.settings.main.folder_settings = Some(true);
                spec.shared_login = Some("/accounts/willow".into());
                let server = McpServerStdio::new("tools", "/bin/tools");
                spec.mcp_servers = vec![McpServer::Stdio(server)];
                let mut environment = given(&spec);
                let settings = claude_options(&spec)["settings"].clone();

                let key = environment.remove("ANTHROPIC_AUTH_TOKEN");
                assert_eq!(key.is_some(), has_provider);
                assert_eq!(settings["env"], json!(environment));
                assert!(!settings.to_string().contains("chat-pass"));
            }
        }
    }

    #[test]
    fn claude_code_is_told_what_agents_md_says_only_where_it_would_read_it() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("work");
        std::fs::create_dir(&folder).unwrap();
        let secret = root.path().join("secret");
        std::fs::write(&secret, "not for the agent").unwrap();
        let mut spec = on_its_own_login(Harness::ClaudeCode);
        spec.folder = folder.to_str().unwrap().to_owned();
        spec.settings.main.extra_instructions = Some("Be brief.".to_owned());
        let told = |spec: &Spec| session_meta(spec).unwrap()["systemPrompt"]["append"].clone();

        let file = folder.join("AGENTS.md");
        std::os::unix::fs::symlink(&secret, &file).unwrap();
        assert_eq!(told(&spec), "Be brief.");

        std::fs::remove_file(&file).unwrap();
        std::fs::write(&file, "Use tabs.").unwrap();
        assert_eq!(told(&spec), "Use tabs.\n\nBe brief.");

        spec.settings.main.folder_settings = Some(true);
        assert_eq!(told(&spec), "Be brief.");

        spec.settings.main.folder_settings = Some(false);
        std::fs::write(folder.join("CLAUDE.md"), "Use spaces.").unwrap();
        assert_eq!(told(&spec), "Be brief.");
    }

    #[test]
    fn claude_code_deletes_old_chats_only_in_a_folder_of_runtime() {
        let mut spec = on_its_own_login(Harness::ClaudeCode);
        spec.shared_settings.delete_files_after_days = Some(7);
        let days = |spec: &Spec| claude_options(spec)["settings"]["cleanupPeriodDays"].clone();
        assert_eq!(days(&spec), Value::Null);

        spec.login = Some("/accounts/willow".into());
        assert_eq!(days(&spec), json!(7));
    }

    #[test]
    fn codex_gets_the_main_settings() {
        let mut spec = on_its_own_login(Harness::Codex);
        assert_eq!(
            json_in(&spec, "CODEX_CONFIG"),
            json!({
                "model_post_turn_compact_threshold_percent": 100,
                "tool_output_token_limit": 7500, "model_reasoning_summary": "auto",
                "service_tier": "default",
                "analytics": { "enabled": false }, "feedback": { "enabled": false },
                "agents": { "max_concurrent_threads_per_session": 4 },
                "features": {
                    "goals": false, "memories": false, "plugins": false, "hooks": false,
                },
            })
        );

        spec.settings.main = all_off();
        spec.settings.main.fast_mode = Some(true);
        spec.settings.main.compaction_instructions = Some("Keep the names.".to_owned());
        spec.settings.main.extra_instructions = Some("Be brief.".to_owned());
        assert_eq!(
            json_in(&spec, "CODEX_CONFIG"),
            json!({
                "model_post_turn_compact_threshold_percent": 100,
                "compact_prompt": "Keep the names.",
                "tool_output_token_limit": 7500, "model_reasoning_summary": "none",
                "service_tier": "priority", "web_search": "disabled",
                "project_doc_max_bytes": 0,
                "analytics": { "enabled": false }, "feedback": { "enabled": false },
                "tools": { "experimental_request_user_input": { "enabled": false } },
                "skills": { "include_instructions": false },
                "agents": { "enabled": false, "max_concurrent_threads_per_session": 4 },
                "features": {
                    "goals": false, "multi_agent_v2": false, "memories": false,
                    "plugins": false, "hooks": false, "shell_tool": false, "unified_exec": false,
                },
            })
        );
    }

    #[test]
    fn an_agent_shortens_its_chats_itself_only_if_a_person_chose_that() {
        let chosen = |harness| {
            let mut spec = on_its_own_login(harness);
            spec.shared_settings.compaction = Some(Compaction::Harness);
            spec
        };
        let claude = chosen(Harness::ClaudeCode);
        let settings = &claude_options(&claude)["settings"];
        assert_eq!(settings["autoCompactEnabled"], true);
        assert_eq!(settings["idleCompaction"], true);
        assert_eq!(given(&claude)["CLAUDE_AUTOCOMPACT_PCT_OVERRIDE"], "80");

        let codex = json_in(&chosen(Harness::Codex), "CODEX_CONFIG");
        assert_eq!(codex["model_post_turn_compact_threshold_percent"], 80);

        let opencode = json_in(&chosen(Harness::OpenCode), "OPENCODE_CONFIG_CONTENT");
        assert_eq!(opencode["compaction"]["auto"], true);
    }

    #[test]
    fn opencode_gets_the_main_settings() {
        let mut spec = on_its_own_login(Harness::OpenCode);
        assert_eq!(
            json_in(&spec, "OPENCODE_CONFIG_CONTENT"),
            json!({
                "automations": false, "compaction": { "auto": false },
                "tool_output": { "max_bytes": 30_000 },
                "instructions": ["/work/AGENTS.md"],
                "permission": {
                    "opencode_api": "deny", "opencode_session_interrupt": "deny",
                    "opencode_session_move": "deny", "opencode_session_prompt": "deny",
                },
                "policies": denied(&OPENCODE_APART),
            })
        );
        for name in WITHOUT_PROJECT {
            assert_eq!(given(&spec)[name], "1");
        }

        spec.settings.main = all_off();
        spec.settings.main.folder_settings = Some(true);
        assert_eq!(given(&spec)["OPENCODE_DISABLE_AUTOUPDATE"], "1");
        assert!(
            !WITHOUT_PROJECT
                .iter()
                .any(|name| given(&spec).contains_key(*name))
        );
        assert_eq!(
            json_in(&spec, "OPENCODE_CONFIG_CONTENT"),
            json!({
                "automations": false, "compaction": { "auto": false },
                "tool_output": { "max_bytes": 30_000 },
                "permission": {
                    "read": "deny", "edit": "deny", "glob": "deny", "grep": "deny",
                    "bash": "deny", "websearch": "deny", "webfetch": "deny", "task": "deny",
                    "question": "deny", "skill": "deny",
                    "opencode_api": "deny", "opencode_session_interrupt": "deny",
                    "opencode_session_move": "deny", "opencode_session_prompt": "deny",
                },
                "policies": denied(&[
                    &OPENCODE_APART[..],
                    &[
                        "read", "edit", "glob", "grep", "shell", "websearch", "webfetch",
                        "subagent", "question", "skill",
                    ],
                ].concat()),
            })
        );
    }

    const OPENCODE_APART: [&str; 4] = [
        "opencode_api",
        "opencode_session_interrupt",
        "opencode_session_move",
        "opencode_session_prompt",
    ];

    fn denied(tools: &[&str]) -> Value {
        let policies = tools.iter().map(|tool| {
            json!({ "action": "tool.use", "resource": format!("{tool}:*"), "effect": "deny" })
        });
        policies.collect()
    }

    #[test]
    fn vibe_gets_the_main_settings() {
        let mut spec = on_its_own_login(Harness::Vibe);
        spec.settings.main = all_off();
        spec.settings.main.longest_command_seconds = Some(60);
        assert_eq!(
            given(&spec),
            [
                (
                    "VIBE_DISABLED_TOOLS",
                    r#"["read_file","write_file","edit","grep","bash","web_search","web_fetch","ask_user_question","cron","create_goal","get_goal","update_goal"]"#,
                ),
                ("VIBE_DISABLED_SKILLS", r#"["*"]"#),
                ("VIBE_ENABLE_BACKGROUND_PROCESSES", "false"),
                ("VIBE_ENABLED_SKILLS", "[]"),
                ("VIBE_ENABLE_SUBAGENTS", "false"),
                ("VIBE_ENABLE_TELEMETRY", "false"),
                ("VIBE_INCLUDE_COMMIT_SIGNATURE", "false"),
                ("VIBE_MAX_CONCURRENT_SUBAGENTS", "4"),
                ("VIBE_TOOLS__BASH__DEFAULT_TIMEOUT", "60"),
                ("VIBE_TOOLS__BASH__MAX_OUTPUT_BYTES", "30000"),
                ("VIBE_TOOLS__BASH__MAX_TIMEOUT_SECONDS", "60"),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into()
        );
    }

    #[test]
    fn codex_and_vibe_start_no_turns_of_their_own_without_any_choice() {
        let codex = json_in(&on_its_own_login(Harness::Codex), "CODEX_CONFIG");
        assert_eq!(codex["features"]["goals"], false);

        let vibe = given(&on_its_own_login(Harness::Vibe));
        assert_eq!(
            vibe["VIBE_DISABLED_TOOLS"],
            r#"["cron","create_goal","get_goal","update_goal"]"#
        );
    }

    #[test]
    fn usage_data_is_sent_only_if_a_person_says_so() {
        for (chosen, is_sent) in [(None, false), (Some(false), false), (Some(true), true)] {
            let spec = |harness| {
                let mut spec = on_its_own_login(harness);
                spec.shared_settings.send_usage_data = chosen;
                spec
            };
            let claude = given(&spec(Harness::ClaudeCode));
            for name in ["DISABLE_TELEMETRY", "DISABLE_ERROR_REPORTING"] {
                assert_eq!(!claude.contains_key(name), is_sent, "{name} {chosen:?}");
            }

            let codex = json_in(&spec(Harness::Codex), "CODEX_CONFIG");
            for name in ["analytics", "feedback"] {
                assert_eq!(
                    codex[name]["enabled"] != false,
                    is_sent,
                    "{name} {chosen:?}"
                );
            }

            let vibe = &given(&spec(Harness::Vibe))["VIBE_ENABLE_TELEMETRY"];
            assert_eq!(*vibe, is_sent.to_string());
        }
    }

    #[test]
    fn a_program_that_runs_outside_a_chat_sends_no_usage_data_either() {
        let started = |harness, arguments: &[&str]| {
            let spec = on_its_own_login(harness);
            launch(&spec, "/bin/agent".as_ref(), arguments).unwrap()
        };
        let (_, _, claude) = started(Harness::ClaudeCode, &["--cli", "auth", "login"]);
        for name in ["DISABLE_TELEMETRY", "DISABLE_ERROR_REPORTING"] {
            assert_eq!(claude[OsStr::new(name)], "1");
        }

        let (_, _, vibe) = started(Harness::Vibe, &["--setup"]);
        assert_eq!(vibe[OsStr::new("VIBE_ENABLE_TELEMETRY")], "false");

        let (_, arguments, codex) = started(Harness::Codex, &[]);
        assert!(arguments.is_empty());
        let config = codex[OsStr::new("CODEX_CONFIG")].to_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(config).unwrap(),
            json!({ "analytics": { "enabled": false }, "feedback": { "enabled": false } })
        );

        let (_, arguments, _) = started(Harness::Codex, &["cli", "logout"]);
        let off = [
            "-c",
            "analytics.enabled=false",
            "-c",
            "feedback.enabled=false",
        ];
        assert_eq!(arguments, [&["cli", "logout"][..], &off].concat());
    }

    #[test]
    fn codex_signs_in_without_a_switch_if_a_person_sends_usage_data() {
        let mut spec = on_its_own_login(Harness::Codex);
        spec.shared_settings.send_usage_data = Some(true);
        let (_, arguments, _) = launch(&spec, "/bin/agent".as_ref(), &["cli", "logout"]).unwrap();
        assert_eq!(arguments, ["cli", "logout"]);
    }

    #[test]
    fn a_refused_setting_reaches_no_agent() {
        for (harness, name, value) in [
            (
                Harness::ClaudeCode,
                "permissions",
                json!({ "allow": ["heron"] }),
            ),
            (Harness::Codex, "features", json!("heron")),
            (Harness::OpenCode, "compaction", json!("heron")),
            (Harness::Vibe, "providers", json!(["heron"])),
        ] {
            let mut spec = on_its_own_login(harness);
            let value = RawJson::of(&value).unwrap();
            spec.settings.own.insert(name.to_owned(), value);
            assert!(!format!("{:?}{:?}", given(&spec), session_meta(&spec)).contains("heron"));
            spec.variables();
        }
    }

    #[test]
    fn an_agents_own_settings_reach_it_under_its_own_names() {
        let own = |spec: &mut Spec, name: &str, value: Value| {
            let value = RawJson::of(&value).unwrap();
            spec.settings.own.insert(name.to_owned(), value);
        };
        let mut claude = on_its_own_login(Harness::ClaudeCode);
        own(&mut claude, "outputStyle", json!("Explanatory"));
        let settings = claude_options(&claude)["settings"].clone();
        assert_eq!(settings["outputStyle"], "Explanatory");

        let mut codex = on_its_own_login(Harness::Codex);
        own(&mut codex, "model_verbosity", json!("low"));
        assert_eq!(json_in(&codex, "CODEX_CONFIG")["model_verbosity"], "low");

        let mut opencode = on_its_own_login(Harness::OpenCode);
        own(&mut opencode, "snapshots", json!(false));
        let config = json_in(&opencode, "OPENCODE_CONFIG_CONTENT");
        assert_eq!(config["snapshots"], false);

        let mut vibe = on_its_own_login(Harness::Vibe);
        own(&mut vibe, "system_prompt_id", json!("short"));
        own(&mut vibe, "enabled_skills", json!(["search-*"]));
        assert_eq!(given(&vibe)["VIBE_SYSTEM_PROMPT_ID"], "short");
        assert_eq!(given(&vibe)["VIBE_ENABLED_SKILLS"], r#"["search-*"]"#);
    }

    #[test]
    fn an_account_is_not_mixed_with_a_login_from_the_environment() {
        let inherited = [
            ("ANTHROPIC_API_KEY", "other"),
            ("CLAUDE_CONFIG_DIR", "other"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "other"),
            ("CODEX_HOME", "other"),
            ("OPENAI_API_KEY", "other"),
            ("OPENCODE_AUTH_CONTENT", "other"),
            ("XDG_DATA_HOME", "other"),
            ("VIBE_HOME", "other"),
            ("MISTRAL_API_KEY", "other"),
        ];
        for (harness, its_own, folder) in [
            (Harness::ClaudeCode, 0..3, "CLAUDE_CONFIG_DIR"),
            (Harness::Codex, 3..5, "CODEX_HOME"),
            (Harness::OpenCode, 5..7, "XDG_DATA_HOME"),
            (Harness::Vibe, 7..9, "VIBE_HOME"),
        ] {
            let mut spec = on_a_provider(harness, ApiFormat::AnthropicMessages);
            spec.provider = None;
            spec.login = Some("/accounts/willow".into());
            let mut environment = environment(&inherited[its_own]);
            set_environment(&spec, &mut environment);

            assert!(!environment.values().any(|value| value == "other"));
            assert_eq!(environment[OsStr::new(folder)], "/accounts/willow");
            assert!(spec.variables().iter().any(|name| name == folder));
        }
    }

    #[test]
    fn claude_code_keeps_only_its_login_in_a_shared_folder() {
        let mut spec = on_its_own_login(Harness::ClaudeCode);
        spec.login = Some("/chats/fern".into());
        assert!(!given(&spec).contains_key(CLAUDE_LOGIN_FOLDER));

        spec.shared_login = Some("/accounts/willow".into());
        assert_eq!(given(&spec)["CLAUDE_CONFIG_DIR"], "/chats/fern");
        assert_eq!(given(&spec)[CLAUDE_LOGIN_FOLDER], "/accounts/willow");
        assert!(spec.variables().contains(&CLAUDE_LOGIN_FOLDER.to_owned()));

        let arguments = ["--cli", "auth", "logout"];
        let (_, _, environment) = launch(&spec, "/bin/agent".as_ref(), &arguments).unwrap();
        assert_eq!(environment[OsStr::new("CLAUDE_CONFIG_DIR")], "/chats/fern");
        assert_eq!(
            environment[OsStr::new(CLAUDE_LOGIN_FOLDER)],
            "/accounts/willow"
        );
    }

    #[test]
    fn claude_code_waits_for_a_person() {
        let mut spec = on_a_provider(Harness::ClaudeCode, ApiFormat::AnthropicMessages);
        spec.provider = None;
        spec.mcp_servers = vec![McpServer::Stdio(McpServerStdio::new("tools", "/bin/tools"))];
        let mut environment = environment(&[]);
        set_environment(&spec, &mut environment);

        let limit = environment[OsStr::new("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT")].to_str();
        let limit = Duration::from_millis(limit.unwrap().parse().unwrap());
        assert!(limit > Harness::ClaudeCode.answer_within());
    }

    #[test]
    fn free_models_use_no_login_and_no_key_of_the_machine() {
        let inherited = [
            ("ANTHROPIC_API_KEY", "other"),
            ("OPENCODE_API_KEY", "other"),
            ("OPENCODE_AUTH_CONTENT", "other"),
            ("OPENCODE_DISABLE_FREE_MODELS", "other"),
            ("XDG_DATA_HOME", "other"),
            ("PATH", "/bin"),
        ];
        let mut spec = on_its_own_login(Harness::OpenCode);
        spec.model = Some(ModelId::new("opencode/big-pickle"));
        spec.login = Some("/logins/free".into());
        spec.only_free_models = true;
        let mut changed = environment(&inherited);
        set_environment(&spec, &mut changed);
        let (_, _, launched) = launch(&spec, Path::new("/bin/opencode"), &[]).unwrap();

        assert!(!changed.values().any(|value| value == "other"));
        assert_eq!(changed[OsStr::new("PATH")], "/bin");
        assert_eq!(changed[OsStr::new("XDG_DATA_HOME")], "/logins/free");
        for environment in [changed, launched] {
            let config = environment[OsStr::new("OPENCODE_CONFIG_CONTENT")].to_str();
            let config: Value = serde_json::from_str(config.unwrap()).unwrap();
            assert_eq!(config["enabled_providers"], json!(["opencode"]));
            assert_eq!(
                config["provider"]["opencode"]["options"]["apiKey"],
                "public"
            );
            assert_eq!(config["small_model"], "opencode/big-pickle");
        }
    }

    #[test]
    fn opencode_stays_apart_from_other_chats_when_it_is_started_outside_a_chat() {
        let spec = on_its_own_login(Harness::OpenCode);

        let (_, _, launched) = launch(&spec, Path::new("/bin/opencode"), &[]).unwrap();

        let config = launched[OsStr::new("OPENCODE_CONFIG_CONTENT")].to_str();
        let config: Value = serde_json::from_str(config.unwrap()).unwrap();
        assert_eq!(
            config,
            json!({
                "automations": false,
                "permission": {
                    "opencode_api": "deny", "opencode_session_interrupt": "deny",
                    "opencode_session_move": "deny", "opencode_session_prompt": "deny",
                },
                "policies": denied(&OPENCODE_APART),
            })
        );
        for name in WITHOUT_PROJECT {
            assert_eq!(launched[OsStr::new(name)], "1");
        }
    }

    #[test]
    fn claude_code_is_told_of_a_model_that_it_may_leave_out() {
        let mut spec = on_its_own_login(Harness::ClaudeCode);
        spec.model = Some(ModelId::new("claude-mythos-5-2"));
        assert_eq!(given(&spec)[CLAUDE_NAMED_MODEL], "claude-mythos-5-2");

        spec.settings.main.send_usage_data = Some(true);
        assert!(!given(&spec).contains_key(CLAUDE_NAMED_MODEL));

        spec.settings.main.send_usage_data = None;
        spec.model = Some(ModelId::new("opus"));
        assert!(!given(&spec).contains_key(CLAUDE_NAMED_MODEL));
    }

    #[test]
    fn opencode_waits_for_a_person_with_our_servers_only() {
        let mut spec = on_a_provider(Harness::OpenCode, ApiFormat::AnthropicMessages);
        spec.mcp_servers = vec![McpServer::Stdio(McpServerStdio::new("tools", "/bin/tools"))];
        let mut environment = environment(&[]);
        set_environment(&spec, &mut environment);

        let config = environment[OsStr::new("OPENCODE_CONFIG_CONTENT")].to_str();
        let config: Value = serde_json::from_str(config.unwrap()).unwrap();
        let limit = Duration::from_millis(config["mcp"]["tools"]["timeout"].as_u64().unwrap());
        assert!(limit > Harness::OpenCode.answer_within());
        assert_eq!(config.pointer("/experimental/mcp_timeout"), None);
    }
}
