//! Finds out whether an agent can be used on this machine, without a chat.

use std::{collections::BTreeMap, ffi::OsStr, io, path::Path, process::Stdio, time::Duration};

use agent_client_protocol::v2::schema::{self, AGENT_METHOD_NAMES};
use runtime_protocol::{
    account::OfferedModel,
    command::{HarnessState, HarnessSummary, ModelSummary},
    id::{HarnessId, ModelId},
    raw::RawJson,
    usage::UsageWindow,
};
use serde::{
    Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

use crate::{
    conversation::{Record, efforts, initialize_params, is_model, models, takes_images},
    harness::Harness,
    process_group::ProcessGroup,
    setup::{command, launch, use_places},
    spec::Spec,
    usage,
    version_1::{self, Version1},
    wire::{self, Envelope},
};

/// Vibe can take half a minute to say its first word on a busy machine.
const PATIENCE: Duration = Duration::from_secs(90);
const GRACE: Duration = Duration::from_secs(5);
/// Claude Code does not know about its login if the machine is too busy to find out
/// in five seconds. It looks again when it is asked again.
const LOGIN_QUESTIONS: usize = 3;
/// Vibe asks its provider, which can be out of reach.
const ACCOUNT_PATIENCE: Duration = Duration::from_secs(20);
const VIBE_ACCOUNT: &str = "_account/read";

/// Starts the agent for a moment and asks whether it is signed in and which
/// models it has. Of the spec, only the harness, its program, wrapper, port, login,
/// `only_free_models` and folder count.
///
/// An agent that is installed and gives no usable answer counts as ready, with
/// no models: starting a chat then shows what is wrong. OpenCode has free models,
/// so it is ready without a login.
pub async fn inspect(spec: &Spec) -> HarnessSummary {
    inspect_with_usage(spec).await.0
}

/// Like [`inspect`], with how much of the account is used. `None` if the agent does not say
/// it here: only Vibe does, for a plan with a limit. Others say it in a chat.
pub async fn inspect_with_usage(spec: &Spec) -> (HarnessSummary, Option<Vec<UsageWindow>>) {
    let harness = spec.harness;
    let summary = |state, takes_images, models| HarnessSummary {
        harness: HarnessId::new(harness.id()),
        account: None,
        sandboxed: false,
        name: harness.name().to_owned(),
        state,
        takes_images,
        models,
    };
    let program = match harness.find_program(spec.program.as_deref()) {
        Ok(program) => program,
        Err(missing) => {
            let help = missing.to_string();
            let summary = summary(HarnessState::NotInstalled { help }, true, Vec::new());
            return (summary, None);
        }
    };

    let findings = ask(spec, &program, false).await;
    let state = if findings.is_signed_out {
        let command = sign_in_command(spec, &program);
        HarnessState::SignedOut { command }
    } else {
        HarnessState::Ready
    };
    let summary = summary(state, !findings.refuses_images, findings.models);
    (summary, findings.usage)
}

/// The models that the agent offers, with the efforts of each. `None` if it gives no
/// list. It is slower than [`inspect`], because the agent has to switch to each model
/// to say which efforts it has. No turn is started.
pub async fn offered_models(spec: &Spec) -> Option<Vec<OfferedModel>> {
    let program = spec.harness.find_program(spec.program.as_deref()).ok()?;
    let findings = ask(spec, &program, true).await;
    let models = findings.models.into_iter().map(|model| OfferedModel {
        efforts: findings
            .efforts
            .get(&model.model)
            .cloned()
            .unwrap_or_default(),
        model: model.model,
        name: model.name,
        context_tokens: None,
        input_price: None,
        output_price: None,
        can_use_tools: None,
        is_unconfirmed: false,
    });
    Some(models.collect()).filter(|models: &Vec<_>| !models.is_empty())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LoginState {
    SignedIn,
    SignedOut,
    /// The agent does not say. Holds what it did instead, in its own words if it gave any.
    Unclear(String),
}

pub(crate) async fn login_state(spec: &Spec) -> LoginState {
    let program = match spec.harness.find_program(spec.program.as_deref()) {
        Ok(program) => program,
        Err(missing) => return LoginState::Unclear(missing.to_string()),
    };
    let findings = ask(spec, &program, false).await;
    match (findings.is_signed_out, findings.is_signed_in) {
        (true, _) => LoginState::SignedOut,
        (false, true) => LoginState::SignedIn,
        (false, false) => LoginState::Unclear(findings.did_instead),
    }
}

#[derive(Default)]
struct Findings {
    is_signed_out: bool,
    /// It said so, or it opened a session, which an agent without a login refuses.
    is_signed_in: bool,
    refuses_images: bool,
    models: Vec<ModelSummary>,
    efforts: BTreeMap<ModelId, Vec<String>>,
    usage: Option<Vec<UsageWindow>>,
    /// What it did last other than answer.
    did_instead: String,
}

impl Findings {
    /// The agent gives its options only if it has a login.
    fn note_options(&mut self, spec: &Spec, options: &[schema::SessionConfigOption]) {
        self.is_signed_in = true;
        self.models = models(spec, options);
    }
}

/// What signs in when it is run in a terminal on this machine.
fn sign_in_command(spec: &Spec, program: &Path) -> String {
    let mut variables = BTreeMap::new();
    use_places(
        spec.harness,
        spec.login.as_deref(),
        spec.shared_login.as_deref(),
        spec.port,
        &mut variables,
    );
    let mut words = Vec::new();
    if !variables.is_empty() {
        words.push("env".to_owned());
    }

    let assignments = variables.iter();
    words.extend(assignments.map(|(name, value)| format!("{}={}", name.display(), quoted(value))));
    let arguments = spec.harness.sign_in_arguments().iter().copied();
    let (program, arguments) = command(&spec.wrapper, program, arguments);
    words.push(quoted(&program));
    words.extend(arguments.iter().map(|it| quoted(it)));
    words.join(" ")
}

fn quoted(word: &OsStr) -> String {
    let word = word.display().to_string();
    let is_plain = |it: char| it.is_ascii_alphanumeric() || "/._-+".contains(it);
    if word.chars().all(is_plain) {
        word
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

async fn ask(spec: &Spec, program: &Path, wants_efforts: bool) -> Findings {
    let mut findings = Findings::default();
    if let Err(error) = ask_into(spec, program, wants_efforts, &mut findings).await {
        findings.did_instead = format!("it stopped: {error}");
    }

    findings
}

async fn ask_into(
    spec: &Spec,
    program: &Path,
    wants_efforts: bool,
    findings: &mut Findings,
) -> io::Result<()> {
    let (program, arguments, environment) = launch(spec, program, spec.harness.arguments())?;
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
    if let Some(mut questions) = Questions::new(spec.harness, &mut process) {
        let answered = timeout(PATIENCE, questions.ask_all(spec, wants_efforts, findings)).await;
        match answered {
            Ok(answered) => answered?,
            Err(_) => {
                let seconds = PATIENCE.as_secs();
                findings.did_instead = format!("it gave no answer in {seconds} seconds");
            }
        }
    }

    let _ = timeout(GRACE, process.wait()).await;
    drop(group);
    Ok(())
}

struct Questions {
    harness: Harness,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    version_1: Version1,
    read: u64,
}

impl Questions {
    fn new(harness: Harness, process: &mut Child) -> Option<Self> {
        Some(Self {
            harness,
            input: process.stdin.take()?,
            output: BufReader::new(process.stdout.take()?).lines(),
            version_1: Version1::default(),
            read: 0,
        })
    }

    async fn ask_all(
        &mut self,
        spec: &Spec,
        wants_efforts: bool,
        findings: &mut Findings,
    ) -> io::Result<()> {
        let initialize = AGENT_METHOD_NAMES.initialize;
        let greeting: Option<schema::InitializeResponse> = self
            .answer(initialize, &initialize_params(), findings)
            .await?;
        let Some(greeting) = greeting else {
            return Ok(());
        };
        let capabilities = greeting.capabilities;
        findings.refuses_images = !takes_images(&capabilities);

        if capabilities.auth.is_some_and(|auth| auth.status.is_some()) {
            for _ in 0..LOGIN_QUESTIONS {
                let request = schema::AuthStatusRequest::new();
                let status: Option<schema::AuthStatusResponse> = self
                    .answer(AGENT_METHOD_NAMES.auth_status, &request, findings)
                    .await?;
                let state = status.map(|status| status.state);
                findings.is_signed_out |= state == Some(schema::AuthState::Unauthenticated);
                findings.is_signed_in |= state == Some(schema::AuthState::Authenticated);
                if state != Some(schema::AuthState::Unknown) {
                    break;
                }
            }
        }

        if findings.is_signed_out {
            return Ok(());
        }

        let has_options = capabilities
            .session
            .as_ref()
            .is_some_and(|it| it.options.is_some());
        if has_options && !wants_efforts {
            let request = schema::SessionOptionsRequest::new(&spec.folder);
            let method = AGENT_METHOD_NAMES.session_options;
            let answer: Option<schema::SessionOptionsResponse> =
                self.answer(method, &request, findings).await?;
            if let Some(answer) = answer {
                findings.note_options(spec, &answer.config_options);
            }
        } else {
            let request = schema::NewSessionRequest::new(&spec.folder);
            let method = AGENT_METHOD_NAMES.session_new;
            let answer: Option<schema::NewSessionResponse> =
                self.answer(method, &request, findings).await?;
            if let Some(answer) = &answer {
                findings.note_options(spec, &answer.config_options);
            }

            if let Some(answer) = &answer
                && wants_efforts
            {
                self.ask_efforts(&answer.session_id, &answer.config_options, findings)
                    .await?;
            }

            if let Some(answer) = &answer
                && self.harness == Harness::Vibe
                && !wants_efforts
            {
                let request = json!({ "sessionId": answer.session_id });
                let account = self.answer::<Value>(VIBE_ACCOUNT, &request, findings);
                if let Ok(account) = timeout(ACCOUNT_PATIENCE, account).await {
                    findings.usage = account?.as_ref().and_then(usage::vibe_windows);
                }
            }

            let can_delete = capabilities.session.is_some_and(|it| it.delete.is_some());
            if let Some(answer) = &answer
                && can_delete
            {
                let request = schema::DeleteSessionRequest::new(answer.session_id.clone());
                let method = AGENT_METHOD_NAMES.session_delete;
                self.answer::<IgnoredAny>(method, &request, findings)
                    .await?;
            }
        }

        Ok(())
    }

    async fn ask_efforts(
        &mut self,
        session: &schema::SessionId,
        options: &[schema::SessionConfigOption],
        findings: &mut Findings,
    ) -> io::Result<()> {
        let Some(option) = options.iter().find(|option| is_model(option)) else {
            return Ok(());
        };
        for model in findings.models.clone() {
            let request = schema::SetSessionConfigOptionRequest::new(
                session.clone(),
                option.config_id.clone(),
                model.model.as_str(),
            );
            let method = AGENT_METHOD_NAMES.session_set_config_option;
            let answer: Option<schema::SetSessionConfigOptionResponse> =
                self.answer(method, &request, findings).await?;
            if let Some(answer) = answer {
                let efforts = efforts(&answer.config_options);
                findings.efforts.insert(model.model, efforts);
            }
        }

        Ok(())
    }

    /// The answer, or `None` if the agent refuses or answers something else.
    async fn answer<A: DeserializeOwned>(
        &mut self,
        method: &str,
        params: &impl Serialize,
        findings: &mut Findings,
    ) -> io::Result<Option<A>> {
        let mut request = wire::request(method, method, params)?;
        if self.harness.speaks_version_1() {
            request = version_1::to_agent(&request)?;
        }

        self.send(&request).await?;
        while let Some(line) = self.output.next_line().await? {
            for line in self.translated(line) {
                let Ok(envelope) = serde_json::from_str::<Envelope>(&line) else {
                    continue;
                };
                let id = envelope.id.as_ref().and_then(|id| id.read::<String>().ok());
                if let (Some(id), Some(_)) = (&envelope.id, &envelope.method) {
                    let refusal = wire::refusal(id, &schema::Error::method_not_found())?;
                    self.send(&refusal).await?;
                }

                if envelope.method.is_some() || id.as_deref() != Some(method) {
                    continue;
                }

                if let Some(error) = &envelope.error {
                    findings.is_signed_out |= error.code == schema::ErrorCode::AuthRequired;
                    findings.did_instead = format!("it said: {}", error.message);
                } else {
                    findings.did_instead = "Runtime could not read its answer".to_owned();
                }

                return Ok(envelope.result());
            }
        }

        findings.did_instead = "it ended without an answer".to_owned();
        Ok(None)
    }

    async fn send(&mut self, message: &RawJson) -> io::Result<()> {
        let line = format!("{}\n", message.as_str());
        self.input.write_all(line.as_bytes()).await
    }

    fn translated(&mut self, line: String) -> Vec<String> {
        if !self.harness.speaks_version_1() {
            return vec![line];
        }

        self.read += 1;
        let records = self.version_1.read(self.read, Record::Output(line));
        let lines = records.into_iter().filter_map(|record| match record {
            Record::Output(line) => Some(line),
            _ => None,
        });
        lines.collect()
    }
}
