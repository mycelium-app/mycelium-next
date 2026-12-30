//! What an app imports from Mycelium, for the window where a person asked for it.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use runtime_protocol::{
    app::{self, ChannelId},
    id::GroupId,
    mycelium::{Answer, Part, Question, Reading},
};

use super::{RequestError, Runtime, unexpected_answer};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FromMycelium<T> {
    Gave(T),
    /// A person has to sign in to Mycelium first.
    SignedOut,
    /// Mycelium has to be updated, and then a person signs in again.
    TooOld,
}

impl Runtime {
    /// The whole document or file. `channel` is the one of the window, and has one
    /// reading at a time.
    pub async fn read_mycelium(
        &self,
        channel: ChannelId,
        reading: Reading,
    ) -> Result<FromMycelium<Vec<u8>>, RequestError> {
        let mut bytes = Vec::new();
        loop {
            let question = Question::Read {
                reading: reading.clone(),
                from: bytes.len() as u64,
            };
            let Part { data, total } = match self.ask_mycelium(channel, question).await? {
                Answer::Part(part) => part,
                Answer::SignedOut => return Ok(FromMycelium::SignedOut),
                Answer::MyceliumIsTooOld => return Ok(FromMycelium::TooOld),
                Answer::GroupIsHere => return Err(unexpected_answer()),
            };
            let more = STANDARD.decode(data).map_err(|_| unexpected_answer())?;
            let is_empty = more.is_empty();
            bytes.extend(more);
            if bytes.len() as u64 == total {
                return Ok(FromMycelium::Gave(bytes));
            }

            if is_empty || bytes.len() as u64 > total {
                return Err(unexpected_answer());
            }
        }
    }

    /// Makes a group of Mycelium here, under the same ID, if there is none yet.
    pub async fn make_group_of_mycelium(
        &self,
        channel: ChannelId,
        group: GroupId,
    ) -> Result<FromMycelium<()>, RequestError> {
        let question = Question::MakeGroup { group };
        match self.ask_mycelium(channel, question).await? {
            Answer::GroupIsHere => Ok(FromMycelium::Gave(())),
            Answer::SignedOut => Ok(FromMycelium::SignedOut),
            Answer::MyceliumIsTooOld => Ok(FromMycelium::TooOld),
            Answer::Part(_) => Err(unexpected_answer()),
        }
    }

    async fn ask_mycelium(
        &self,
        channel: ChannelId,
        question: Question,
    ) -> Result<Answer, RequestError> {
        let command = app::Command::Mycelium { channel, question };
        match self.ask(command).await? {
            app::Reply::Mycelium(answer) => Ok(answer),
            _ => Err(unexpected_answer()),
        }
    }
}
