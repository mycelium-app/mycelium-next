//! Reads what an app imports out of Mycelium, for the window where a person asked for it.

use runtime_protocol::{
    app::{self, ChannelId},
    command::{CommandError, ErrorReason, MachineSummary, Reply},
    mycelium::{Answer, Question, Reading},
};
use serde_json::{Map, Value, json};

use crate::{channels::Channels, chats::Chats, mycelium::Problem, refusal::refusal};

impl Chats {
    pub async fn ask_mycelium(
        &self,
        channels: &Channels,
        channel: ChannelId,
        question: Question,
    ) -> Result<Reply, CommandError> {
        channels.check_window_here(channel)?;
        let answer = match question {
            Question::Read { reading, from } => {
                let read = if from == 0 {
                    self.read_from_mycelium(&reading).await?
                } else {
                    Read::Before
                };
                match read {
                    Read::Whole(bytes) => channels.keep_reading(channel, reading.clone(), bytes)?,
                    Read::Before => {}
                    Read::Not(answer) => return Ok(reply(answer)),
                }

                Answer::Part(channels.part_of_reading(channel, &reading, from)?)
            }
            Question::MakeGroup { group } => match self.make_group_of_mycelium(group).await? {
                Some(answer) => answer,
                None => Answer::GroupIsHere,
            },
        };
        Ok(reply(answer))
    }

    async fn read_from_mycelium(&self, reading: &Reading) -> Result<Read, CommandError> {
        let Some(login) = self.imports().login_if_signed_in() else {
            return Ok(Read::Not(Answer::SignedOut));
        };
        let lists: &[&str] = match reading {
            Reading::Assistants => &["groups", "machines", "assistants", "schedules", "projects"],
            Reading::Duties => &["groups", "machines", "duties", "projects"],
            Reading::AssistantFile { assistant, path } => {
                return match login.assistant_file(*assistant, path).await {
                    Ok(file) => Ok(Read::Whole(file)),
                    Err(problem) => self.imports().answer_problem(&problem).map(Read::Not),
                };
            }
        };
        let setup = match login.setup().await {
            Ok(setup) => setup,
            Err(problem) => return self.imports().answer_problem(&problem).map(Read::Not),
        };
        let document = document(setup, lists, &self.network().machines());
        let document = document.ok_or_else(|| {
            let unreadable = Problem::Unreadable.to_string();
            refusal(ErrorReason::Unavailable, unreadable)
        })?;
        Ok(Read::Whole(document.to_string().into_bytes()))
    }
}

enum Read {
    Whole(Vec<u8>),
    /// The channel has it already.
    Before,
    Not(Answer),
}

fn reply(answer: Answer) -> Reply {
    Reply::App(app::Reply::Mycelium(answer))
}

/// `None` if one of the lists is missing.
fn document(
    mut setup: Map<String, Value>,
    lists: &[&str],
    machines_here: &[MachineSummary],
) -> Option<Value> {
    let mut document = Map::new();
    for name in lists {
        let mut list = setup.remove(*name).filter(Value::is_array)?;
        if *name == "machines" {
            for machine in list.as_array_mut()? {
                let same = same_machine(machine, machines_here);
                machine.as_object_mut()?.insert(
                    "runtime_machine".to_owned(),
                    json!(same.map(|it| &it.machine)),
                );
            }
        }

        document.insert((*name).to_owned(), list);
    }

    Some(Value::Object(document))
}

fn same_machine<'a>(
    machine: &Value,
    machines_here: &'a [MachineSummary],
) -> Option<&'a MachineSummary> {
    let names = [&machine["name"], &machine["hostname"]];
    let names = names.map(|name| name.as_str().unwrap_or_default().to_lowercase());
    let mut same = machines_here
        .iter()
        .filter(|here| names.contains(&here.name.to_lowercase()));
    let first = same.next()?;
    same.next().is_none().then_some(first)
}
