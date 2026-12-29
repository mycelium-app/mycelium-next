//! What apps store in the ledger for the agents of their chats.

use runtime_protocol::{
    app::{Address, NetworkIdentity, Scope},
    id::AppId,
    log::InputsGiven,
};

use serde::de::DeserializeOwned;

use super::*;

pub(super) const READ_INPUTS: &str = "read_app_inputs";

/// Any machine of the network asks for the key that the tool calls of agents are signed with.
pub(super) const READ_IDENTITY: &str = "read_identity";

/// The machine that runs a chat asks for what an app gives its agent.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ReadInputs {
    chat: ChatId,
    term: Term,
    given: InputsGiven,
}

/// What an app gives an agent now. The variables can hold secrets.
#[derive(Default, Serialize, Deserialize)]
pub struct AppInputs {
    pub instructions: Option<String>,
    pub environment: BTreeMap<String, String>,
}

impl AppInputs {
    /// Differs whenever the inputs do. `None` if there are none.
    pub fn digest(&self) -> Result<Option<String>> {
        if self.instructions.is_none() && self.environment.is_empty() {
            return Ok(None);
        }

        let digest = blake3::hash(&serde_json::to_vec(self)?);
        Ok(Some(digest.to_hex().to_string()))
    }
}

impl Network {
    /// Returns once the servers of apps run on this machine, or once they do not.
    pub async fn until_apps_run(&self, wanted: bool) {
        let mut settings = self.follow_settings();
        while self.runs_apps() != wanted {
            if settings.changed().await.is_err() {
                return pending().await;
            }
        }
    }

    fn runs_apps(&self) -> bool {
        let Ok(place) = self.place() else {
            return true;
        };
        let machine = place.settings_of(place.mesh.machine());
        machine.is_some_and(|machine| machine.role != Role::Viewer)
    }

    /// `None` in no network. Waits until a control plane node has told it once.
    pub async fn identity_for_apps(&self) -> Option<NetworkIdentity> {
        loop {
            match self.known_identity().await {
                Ok(identity) => return identity,
                Err(_) => sleep(ASK_AGAIN).await,
            }
        }
    }

    async fn known_identity(&self) -> Result<Option<NetworkIdentity>> {
        let Ok(place) = self.place() else {
            return Ok(None);
        };
        if let Ok(identity) = place.identity() {
            return Ok(Some(identity));
        }

        let machine = place.mesh.machine();
        let file = self.0.folder.join("identity.json");
        let kept = file.clone();
        let kept = blocking(move || fs::read(kept)).await;
        let kept = kept
            .ok()
            .and_then(|kept| serde_json::from_slice::<NetworkIdentity>(&kept).ok());
        if let Some(identity) = kept.filter(|kept| kept.machine == *machine) {
            return Ok(Some(identity));
        }

        let asked = place.ask_control_plane::<NetworkIdentity>(READ_IDENTITY, &());
        let told = asked.await.map_err(|error| anyhow!(error.message))?;
        let identity = NetworkIdentity {
            machine: machine.clone(),
            ..told
        };
        let content = serde_json::to_vec(&identity)?;
        blocking(move || write_private(&file, &content)).await?;
        Ok(Some(identity))
    }

    /// What the app that started a chat of this machine gives its agent now. Leaves out
    /// what it named no record for, or deleted.
    pub async fn app_inputs(
        &self,
        chat: ChatId,
        term: Term,
        given: &InputsGiven,
    ) -> Answer<AppInputs> {
        let place = self.place()?;
        let question = ReadInputs {
            chat,
            term,
            given: given.clone(),
        };
        match place.read_inputs(place.mesh.machine(), &question) {
            Err(error) if is_worth_asking_another(&error) => {
                place.ask_control_plane(READ_INPUTS, &question).await
            }
            answer => answer,
        }
    }
}

impl Place {
    /// A chat's log names the records, and any machine that had the chat wrote the log. So
    /// this answers only the chat's owner, and only with records of the chat's own group.
    pub(super) fn read_inputs(
        &self,
        machine: &MachineId,
        question: &ReadInputs,
    ) -> Answer<AppInputs> {
        let facts = self.facts()?;
        let chat = owned_chat(&facts, question.chat, question.term)?;
        let rules = rules(&facts.settings);
        let owner = rules.identify(machine, &chat, question.term);
        owner.map_err(not_allowed)?;
        let InputsGiven { app, inputs } = &question.given;
        let instructions = self.input(app, chat.group, inputs.instructions.as_ref())?;
        let environment = self.input(app, chat.group, inputs.environment.as_ref())?;
        Ok(AppInputs {
            instructions,
            environment: environment.unwrap_or_default(),
        })
    }

    fn input<T: DeserializeOwned>(
        &self,
        app: &AppId,
        group: Option<GroupId>,
        record: Option<&Address>,
    ) -> Answer<Option<T>> {
        let Some(address) = record else {
            return Ok(None);
        };
        if address.scope != Scope::Group(group) {
            return Err(refusal(
                ErrorReason::NotAllowed,
                format!("The app {app} keeps what this chat needs outside the chat's group"),
            ));
        }

        let record = self.ledger()?.record(app, address).map_err(not_changed)?;
        let value = record.map(|record| record.value.read::<T>());
        value.transpose().map_err(|_| {
            let key = &address.key;
            refusal(
                ErrorReason::InvalidRequest,
                format!("The app {app} wrote something else to {key} than this chat can use"),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::app::{self, AgentInputs, Expects};

    use serde_json::json;

    use super::{super::tools::tests::two_nodes, *};

    async fn write(network: &Network, record: &Address, value: Option<serde_json::Value>) {
        let place = network.place().unwrap();
        let change = app::Change {
            address: record.clone(),
            value: value.map(|value| RawJson::of(&value).unwrap()),
            expects: Expects::Anything,
        };
        let ledger = place.ledger().unwrap();
        let (app, changes) = (AppId::new("notes"), [change]);
        let written = ledger.write_records(&app, &changes, |_| Ok(()));
        written.await.unwrap();
    }

    fn given(record: &Address) -> InputsGiven {
        InputsGiven {
            app: AppId::new("notes"),
            inputs: AgentInputs {
                instructions: Some(record.clone()),
                environment: None,
            },
        }
    }

    fn in_scope(scope: Scope) -> Address {
        Address {
            scope,
            key: "chats/one".to_owned(),
        }
    }

    #[tokio::test]
    async fn an_agent_gets_the_text_that_its_app_wrote_last() {
        let ([atlas, orion], _) = two_nodes().await;
        let chat = ChatId::generate();
        let create = ChatChange::create(None, &ChatFolder::Throwaway, PlaceChoice::default());
        atlas.0.change_chat(chat, create).await.unwrap();
        let record = in_scope(Scope::Group(None));
        let given = given(&record);
        let read = async || {
            let inputs = atlas.0.app_inputs(chat, Term::FIRST, &given).await;
            inputs.map(|inputs| inputs.instructions)
        };

        assert_eq!(read().await.unwrap(), None);
        write(&atlas.0, &record, Some("Be brief.".into())).await;
        assert_eq!(read().await.unwrap().unwrap(), "Be brief.");
        write(&atlas.0, &record, Some("Be kind.".into())).await;
        assert_eq!(read().await.unwrap().unwrap(), "Be kind.");
        write(&atlas.0, &record, Some(7.into())).await;
        let refused = read().await.unwrap_err();
        assert_eq!(refused.reason, ErrorReason::InvalidRequest);
        write(&atlas.0, &record, None).await;
        assert_eq!(read().await.unwrap(), None);

        let elsewhere = orion.0.app_inputs(chat, Term::FIRST, &given);
        assert!(elsewhere.await.is_err());
    }

    #[tokio::test]
    async fn an_agent_gets_the_variables_of_its_app_and_a_change_is_noticed() {
        let ([atlas, _orion], _) = two_nodes().await;
        let chat = ChatId::generate();
        let create = ChatChange::create(None, &ChatFolder::Throwaway, PlaceChoice::default());
        atlas.0.change_chat(chat, create).await.unwrap();
        let record = in_scope(Scope::Group(None));
        let given = InputsGiven {
            app: AppId::new("notes"),
            inputs: AgentInputs {
                instructions: None,
                environment: Some(record.clone()),
            },
        };
        let read = async || atlas.0.app_inputs(chat, Term::FIRST, &given).await;

        let none = read().await.unwrap();
        write(&atlas.0, &record, Some(json!({ "NOTES_KEY": "one" }))).await;
        let first = read().await.unwrap();
        write(&atlas.0, &record, Some(json!({ "NOTES_KEY": "two" }))).await;
        let second = read().await.unwrap();
        write(&atlas.0, &record, Some(json!({ "NOTES_KEY": 3 }))).await;
        let refused = read().await.err().unwrap();

        assert_eq!(none.digest().unwrap(), None);
        assert_eq!(first.environment["NOTES_KEY"], "one");
        assert_eq!(second.environment["NOTES_KEY"], "two");
        assert_ne!(first.digest().unwrap(), second.digest().unwrap());
        assert_eq!(refused.reason, ErrorReason::InvalidRequest);
        assert!(!refused.message.contains('3'), "{}", refused.message);
    }

    #[tokio::test]
    async fn a_chat_never_reads_a_record_outside_its_own_group() {
        let ([atlas, _orion], _) = two_nodes().await;
        let chat = ChatId::generate();
        let create = ChatChange::create(None, &ChatFolder::Throwaway, PlaceChoice::default());
        atlas.0.change_chat(chat, create).await.unwrap();

        for scope in [Scope::Network, Scope::Group(Some(GroupId::generate()))] {
            let given = given(&in_scope(scope));
            let read = atlas.0.app_inputs(chat, Term::FIRST, &given);
            let refused = read.await.err().unwrap();
            assert_eq!(refused.reason, ErrorReason::NotAllowed);
        }
    }
}
