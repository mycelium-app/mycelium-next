//! Imports the assistants and projects that a person chose from Mycelium.

use std::path::{Path, PathBuf};

use futures_util::future::join_all;
use runtime_client::app::FromMycelium;
use runtime_protocol::{
    app::{Change, ChannelId, Expects, OpenedBy},
    id::GroupId,
    mycelium::Reading,
};
use tokio::task::spawn_blocking;
use workspaces_protocol::{
    import::{Answer, Choice, Noted, Of, Outcome},
    message::Request,
    record::{Assistant, AssistantId, Key, Project, Secret},
};

use crate::{
    files, folders,
    mycelium::{Mycelium, NewAssistant, NewFolder, NewProject, Plan, count},
    problem::Problem,
    server::Server,
    store::{MOST_CHANGES, json},
};

/// Of the values in one write, which leaves room for their keys.
const LARGEST_WRITE: usize = 200 * 1024;

impl Server {
    pub async fn find_to_import(&self, channel: ChannelId) -> Result<Answer, Problem> {
        let plan = match self.plan(channel).await? {
            Ok(plan) => plan,
            Err(answer) => return Ok(answer),
        };
        let state = self.state();
        let keys = || state.records.iter().map(|((_, key), _)| key);
        let assistants = keys().filter_map(|key| match key {
            Key::Assistant(id) => Some(*id),
            _ => None,
        });
        let projects = keys().filter_map(|key| match key {
            Key::Project(id) => Some(*id),
            _ => None,
        });
        Ok(Answer::Found(
            plan.found(&assistants.collect(), &projects.collect()),
        ))
    }

    /// What a person has here already stays as it is.
    pub async fn import(
        &self,
        channel: ChannelId,
        by: &OpenedBy,
        choice: &Choice,
    ) -> Result<Answer, Problem> {
        let plan = match self.plan(channel).await? {
            Ok(plan) => plan,
            Err(answer) => return Ok(answer),
        };
        let mut outcome = Outcome {
            left_out: plan.left_out,
            ..Outcome::default()
        };
        for new in &plan.assistants {
            if choice.assistants.contains(&new.id) {
                let imported = self.import_assistant(channel, by, new).await;
                let of = Of::Assistant {
                    icon: new.record.icon.clone(),
                    colour: new.record.colour.clone(),
                };
                note(&mut outcome, of, &new.record.name, imported);
            }
        }

        for new in &plan.projects {
            if choice.projects.contains(&new.id) {
                let imported = self.import_project(channel, by, new).await;
                note(
                    &mut outcome,
                    Of::Project { group: new.group },
                    &new.name,
                    imported,
                );
            }
        }

        Ok(Answer::Imported(outcome))
    }

    async fn plan(&self, channel: ChannelId) -> Result<Result<Plan, Answer>, Problem> {
        if !self.state().is_read {
            return Err(Problem::other(
                "This machine does not reach its network yet. Try again",
            ));
        }

        let document = match self
            .runtime
            .read_mycelium(channel, Reading::Assistants)
            .await?
        {
            FromMycelium::Gave(document) => document,
            FromMycelium::SignedOut => return Ok(Err(Answer::SignedOut)),
            FromMycelium::TooOld => return Ok(Err(Answer::MyceliumIsTooOld)),
        };
        let mycelium: Mycelium = serde_json::from_slice(&document)
            .map_err(|_| Problem::other("Mycelium answered something that cannot be read"))?;
        Ok(Ok(mycelium.plan(self.now())))
    }

    /// Makes the group of Mycelium if there is none, and checks that the window may see it.
    async fn open_group(
        &self,
        channel: ChannelId,
        by: &OpenedBy,
        group: Option<GroupId>,
    ) -> Result<(), Problem> {
        if let Some(group) = group {
            let made = self.runtime.make_group_of_mycelium(channel, group);
            gave(made.await?)?;
        }

        if !self.may_see(by, group).await {
            return Err(Problem::NotAllowed);
        }

        Ok(())
    }

    /// The group of a record, if there is one here.
    fn group_of(&self, wanted: &Key) -> Option<Option<GroupId>> {
        let state = self.state();
        let mut places = state.records.iter().map(|(place, _)| place);
        places.find(|(_, key)| key == wanted).map(|(of, _)| *of)
    }

    async fn import_assistant(
        &self,
        channel: ChannelId,
        by: &OpenedBy,
        new: &NewAssistant,
    ) -> Result<Vec<String>, Problem> {
        let key = Key::Assistant(new.id);
        let (group, assistant, mut notes) = if let Some(group) = self.group_of(&key) {
            if !self.may_see(by, group).await {
                return Err(Problem::NotAllowed);
            }

            let kept: Assistant = self.read_record(group, &key).await?;
            let notes = vec!["It was here already, and stays as it is".to_owned()];
            (group, kept, notes)
        } else {
            self.open_group(channel, by, new.group).await?;
            self.save_new_assistant(new).await?;
            (new.group, new.record.clone(), new.notes.clone())
        };

        if !new.files.is_empty() {
            let files = self.import_files(channel, group, new.id, &assistant, &new.files);
            notes.extend(files.await);
        }

        Ok(notes)
    }

    /// The assistant comes last, so that one that is here is complete.
    async fn save_new_assistant(&self, new: &NewAssistant) -> Result<(), Problem> {
        let mut changes = Vec::new();
        let mut put = |key: Key, value, expects| {
            changes.push(Change {
                address: key.address(new.group),
                value: Some(value),
                expects,
            });
        };
        if let Some(instructions) = &new.instructions {
            put(
                Key::Instructions(new.id),
                json(instructions)?,
                Expects::Anything,
            );
        }

        for name in &new.secrets {
            let wanted = Secret::Wanted {
                reason: "It had this secret in Mycelium".to_owned(),
                at: new.record.created_at,
            };
            put(
                Key::Secret(new.id, name.clone()),
                json(&wanted)?,
                Expects::Anything,
            );
        }

        for (id, schedule) in &new.schedules {
            put(
                Key::Schedule(new.id, *id),
                json(schedule)?,
                Expects::Anything,
            );
        }

        put(Key::Assistant(new.id), json(&new.record)?, Expects::Nothing);
        let mut write = Vec::new();
        let mut size = 0;
        for change in changes {
            let value = change.value.as_ref();
            let more = value.map_or(0, |value| value.as_str().len());
            if write.len() == MOST_CHANGES || size + more > LARGEST_WRITE {
                self.write(std::mem::take(&mut write)).await?;
                size = 0;
            }

            size += more;
            write.push(change);
        }

        self.write(write).await
    }

    /// Puts the files into the folder of the assistant's chat, which starts without a
    /// message. Files that are there already stay. Returns what a person has to know.
    async fn import_files(
        &self,
        channel: ChannelId,
        group: Option<GroupId>,
        id: AssistantId,
        assistant: &Assistant,
        paths: &[String],
    ) -> Option<String> {
        let folder = async {
            let chat = self.chat_of(group, id, assistant).await?;
            Ok::<_, Problem>(PathBuf::from(self.prepare(chat, None).await?.folder))
        };
        let folder = match folder.await {
            Ok(folder) => folder,
            Err(problem) => {
                let files = count(paths.len(), "file");
                return Some(format!("Left out {files}: {problem}"));
            }
        };
        let mut left_out = Vec::new();
        for path in paths {
            let copied = self.import_file(channel, &folder, id, path).await;
            if let Err(problem) = copied {
                left_out.push((path, problem));
            }
        }

        let (path, problem) = left_out.first()?;
        Some(match left_out.len() {
            1 => format!("Left out {path}: {problem}"),
            many => format!("Left out {many} files, the first is {path}: {problem}"),
        })
    }

    async fn import_file(
        &self,
        channel: ChannelId,
        folder: &Path,
        id: AssistantId,
        path: &str,
    ) -> Result<(), Problem> {
        let (place, name) = (folder.to_owned(), path.to_owned());
        let is_there = in_background(move || Ok(place.join(name).symlink_metadata().is_ok()));
        if is_there.await? {
            return Ok(());
        }

        let assistant = id.to_string().parse();
        let reading = Reading::AssistantFile {
            assistant: assistant.map_err(|_| Problem::Gone)?,
            path: path.to_owned(),
        };
        let bytes = gave(self.runtime.read_mycelium(channel, reading).await?)?;
        let (place, name) = (folder.to_owned(), path.to_owned());
        in_background(move || files::create(&place, &name, &bytes)).await
    }

    async fn import_project(
        &self,
        channel: ChannelId,
        by: &OpenedBy,
        new: &NewProject,
    ) -> Result<Vec<String>, Problem> {
        let mut notes = new.notes.clone();
        let checked = join_all(new.folders.iter().map(|folder| self.check(folder))).await;
        let mut folders = Vec::new();
        for (folder, problem) in new.folders.iter().zip(checked) {
            match problem {
                None => folders.push(folder),
                Some(problem) => {
                    let name = &folder.machine_name;
                    notes.push(format!("Left out the folder on {name}, {problem}"));
                }
            }
        }

        let key = Key::Project(new.id);
        let here = self.group_of(&key);
        if here.is_none() && folders.is_empty() {
            let why = notes.join(". ");
            return Err(Problem::Other(why));
        }

        let group = here.unwrap_or(new.group);
        if here.is_some() {
            notes.insert(0, "It was here already, and keeps its folders".to_owned());
            if !self.may_see(by, group).await {
                return Err(Problem::NotAllowed);
            }
        } else {
            self.open_group(channel, by, group).await?;
        }

        self.update(group, &key, |old: Option<Project>| {
            let mut project = old.unwrap_or_else(|| Project {
                name: new.name.clone(),
                folders: Default::default(),
            });
            for NewFolder { machine, path, .. } in &folders {
                let known = project.folders.entry(machine.clone());
                known.or_insert_with(|| path.clone());
            }

            Ok(Some(project))
        })
        .await?;
        Ok(notes)
    }

    /// Why the folder cannot be used, to end a sentence about it.
    async fn check(&self, folder: &NewFolder) -> Option<String> {
        let path = Some(folder.path.clone());
        let is_here = self.state().machine.as_ref() == Some(&folder.machine);
        let listed = if is_here {
            in_background(move || folders::list(path.as_deref())).await
        } else {
            let request = Request::Folders { path };
            self.ask_machine(folder.machine.clone(), request, None)
                .await
        };
        match listed {
            Ok(_) => None,
            Err(Problem::Runtime(_)) => Some("which is offline".to_owned()),
            Err(_) => Some(format!("where {} cannot be opened", folder.path)),
        }
    }
}

fn note(outcome: &mut Outcome, of: Of, name: &str, imported: Result<Vec<String>, Problem>) {
    let notes = match imported {
        Ok(notes) => {
            outcome.imported += 1;
            notes
        }
        Err(problem) => vec![format!("Not imported: {problem}")],
    };
    if !notes.is_empty() {
        outcome.notes.push(Noted {
            of,
            name: name.to_owned(),
            notes,
        });
    }
}

fn gave<T>(answer: FromMycelium<T>) -> Result<T, Problem> {
    match answer {
        FromMycelium::Gave(it) => Ok(it),
        FromMycelium::SignedOut | FromMycelium::TooOld => {
            Err(Problem::other("The sign-in to Mycelium has ended"))
        }
    }
}

async fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Problem> + Send + 'static,
) -> Result<T, Problem> {
    let done = spawn_blocking(work).await;
    done.map_err(|error| Problem::other(error.to_string()))?
}
