use std::{path::Path, process::Stdio, time::Duration};

use runtime_harness::{
    conversation::{Conversation, Record},
    harness::Harness,
    spec::{Spec, Start},
};
use runtime_protocol::{
    id::PromptId,
    log::{Event, ExitCause},
    raw::RawJson,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
};

const PATIENCE: Duration = Duration::from_secs(20);

pub fn spec(folder: &Path, start: Start) -> Spec {
    Spec {
        harness: Harness::Mock,
        program: None,
        wrapper: Vec::new(),
        port: None,
        login: None,
        hidden_login: None,
        shared_login: None,
        only_free_models: false,
        model: None,
        effort: None,
        options: Vec::new(),
        instructions: None,
        environment: Default::default(),
        git: Default::default(),
        shared_settings: Default::default(),
        settings: Default::default(),
        provider: None,
        web_search: true,
        folder: folder.to_str().expect("a readable path").to_owned(),
        start,
        moved: None,
        mcp_servers: Vec::new(),
    }
}

pub fn text(words: &str) -> RawJson {
    let blocks = serde_json::json!([{ "type": "text", "text": words }]);
    RawJson::of(&blocks).expect("valid JSON")
}

/// Runs a conversation with `acp_mock` over plain pipes, and keeps the journal
/// that the keeper would.
pub struct Chat {
    pub spec: Spec,
    pub conversation: Conversation,
    pub journal: Vec<Record>,
    pub events: Vec<Event>,
    process: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl Chat {
    pub fn start(spec: Spec, folder: &Path, script: &serde_json::Value) -> Self {
        let script_file = folder.join("script.json");
        std::fs::write(&script_file, script.to_string()).expect("the script is written");
        let mut process = Command::new(acp_mock::binary())
            .arg("--script")
            .arg(script_file)
            .arg("--sessions")
            .arg(folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("the mock starts");
        let output = process.stdout.take().expect("a pipe");
        Self {
            spec,
            conversation: Conversation::default(),
            journal: Vec::new(),
            events: Vec::new(),
            input: process.stdin.take().expect("a pipe"),
            output: BufReader::new(output).lines(),
            process,
        }
    }

    pub async fn send(&mut self, message: Option<RawJson>) {
        let message = message.expect("a message to send");
        self.write(&message).await;
    }

    pub async fn prompt(&mut self, id: PromptId, words: &str) {
        let message = self.conversation.prompt(&self.spec, id, &text(words));
        self.send(message.expect("a prompt")).await;
    }

    /// Reads until an event matches, and returns it.
    pub async fn until(&mut self, matches: impl Fn(&Event) -> bool) -> Event {
        let mut seen = self.events.len();
        loop {
            if let Some(event) = self.events[seen..].iter().find(|event| matches(event)) {
                return event.clone();
            }

            seen = self.events.len();
            self.step().await;
        }
    }

    pub async fn kill(&mut self) {
        self.process.kill().await.expect("the mock is killed");
        self.observe(Record::Exited {
            cause: ExitCause::Stopped,
            detail: "killed".to_owned(),
        });
    }

    async fn step(&mut self) {
        let own = self.conversation.next_message(&self.spec);
        if let Some(message) = own.expect("a message") {
            self.write(&message).await;
            return;
        }

        let line = tokio::time::timeout(PATIENCE, self.output.next_line()).await;
        match line.expect("the mock says something in time") {
            Ok(Some(line)) => self.observe(Record::Output(line)),
            _ => {
                let status = self.process.wait().await.expect("an exit status");
                self.observe(Record::Exited {
                    cause: ExitCause::Crashed,
                    detail: status.to_string(),
                });
            }
        }
    }

    async fn write(&mut self, message: &RawJson) {
        let line = format!("{}\n", message.as_str());
        self.observe(Record::Input(message.as_str().to_owned()));
        let written = self.input.write_all(line.as_bytes()).await;
        written.expect("the mock reads its input");
    }

    fn observe(&mut self, record: Record) {
        self.journal.push(record.clone());
        self.events
            .extend(self.conversation.observe(&self.spec, record));
    }
}
