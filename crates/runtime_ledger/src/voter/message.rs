use std::{io, time::Duration};

use openraft::{
    RaftNetworkFactory,
    alias::VoteOf,
    error::{RPCError, ReplicationClosed, StreamingError, Unreachable},
    network::{RPCOption, RaftNetworkV2},
    raft::{
        AppendEntriesRequest, AppendError, AppendResult, SnapshotResponse, StreamAppendError,
        TransferLeaderRequest, TransferLeaderResponse, VoteRequest, VoteResponse,
    },
};
use runtime_protocol::id::MachineId;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

use super::types::{Change, LogId, Row, Seat, Snapshot, SnapshotMeta, Types, Vote};
use crate::renewal::RenewalRequest;

const ANSWER_WITHIN: Duration = Duration::from_secs(5);
const RENEWED_WITHIN: Duration = Duration::from_secs(10);
/// How long a change waits for a slow disk. Less than a machine waits for
/// another one that makes the change for it.
pub(crate) const SAVED_WITHIN: Duration = Duration::from_secs(45);
const SNAPSHOT_WITHIN: Duration = Duration::from_secs(300);

/// A question for another voter. Pass its answer to `reply`, or drop `reply`
/// if the voter could not be reached. Once `reply` is closed, nobody waits for
/// the answer any more.
#[derive(Debug)]
pub struct Outgoing {
    pub to: MachineId,
    pub question: Vec<u8>,
    pub reply: oneshot::Sender<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Question {
    Append(AppendEntriesRequest<Types>),
    Vote(VoteRequest<Types>),
    PreVote(VoteRequest<Types>),
    Snapshot {
        vote: Vote,
        meta: SnapshotMeta,
        rows: Vec<Row>,
    },
    HandOver(TransferLeaderRequest<Types>),
    Members,
    Propose {
        seen: LogId,
        change: Change,
    },
    Renew {
        machine: MachineId,
        request: RenewalRequest,
    },
}

impl Question {
    pub(crate) fn is_renewal_of(&self, id: &MachineId) -> bool {
        matches!(self, Self::Renew { machine, .. } if machine == id)
    }

    /// How long the asker waits for an answer.
    pub(crate) fn answer_within(&self) -> Duration {
        match self {
            Self::Snapshot { .. } => SNAPSHOT_WITHIN,
            Self::Propose { .. } => SAVED_WITHIN,
            Self::Renew { .. } => RENEWED_WITHIN,
            _ => ANSWER_WITHIN,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Proposed {
    Done(LogId),
    /// The ledger changed since `seen`. Nothing was written.
    Outdated,
    /// Another machine leads, or none. The change may still be made later.
    NotLeading,
    /// The leader cannot reach most of the votes, and the change may still be made later.
    /// Or an older version asked for a change that is too large, and it was not made.
    OutOfTouch,
}

pub(super) type AppendAnswer = Result<Option<LogId>, StreamAppendError<Types>>;

#[derive(Clone)]
pub(crate) struct Post(pub(super) mpsc::UnboundedSender<Outgoing>);

pub(crate) struct Peer {
    to: MachineId,
    post: Post,
}

fn unreachable(error: impl std::error::Error + 'static) -> Unreachable<Types> {
    Unreachable::new(&error)
}

impl Post {
    pub(crate) fn peer(&self, to: MachineId) -> Peer {
        Peer {
            to,
            post: self.clone(),
        }
    }
}

impl Peer {
    pub(crate) async fn ask<T: DeserializeOwned>(
        &self,
        question: &Question,
    ) -> Result<T, Unreachable<Types>> {
        let limit = question.answer_within();
        let question = serde_json::to_vec(question).map_err(unreachable)?;
        let (reply, answer) = oneshot::channel();
        let outgoing = Outgoing {
            to: self.to.clone(),
            question,
            reply,
        };
        self.post
            .0
            .send(outgoing)
            .map_err(|_| unreachable(io::Error::from(io::ErrorKind::NotConnected)))?;
        let answer = timeout(limit, answer).await.map_err(unreachable)?;
        let answer = answer.map_err(unreachable)?;
        serde_json::from_slice(&answer).map_err(unreachable)
    }
}

impl RaftNetworkFactory<Types> for Post {
    type Network = Peer;

    async fn new_client(&mut self, to: MachineId, _: &Seat) -> Peer {
        self.peer(to)
    }
}

impl RaftNetworkV2<Types> for Peer {
    type SnapshotData = Vec<Row>;

    async fn append_entries(
        &mut self,
        request: AppendEntriesRequest<Types>,
        _: RPCOption,
    ) -> Result<AppendResult<Types>, RPCError<Types>> {
        let answer: AppendAnswer = self.ask(&Question::Append(request)).await?;
        Ok(answer.map_err(AppendError::from))
    }

    async fn vote(
        &mut self,
        request: VoteRequest<Types>,
        _: RPCOption,
    ) -> Result<VoteResponse<Types>, RPCError<Types>> {
        Ok(self.ask(&Question::Vote(request)).await?)
    }

    async fn pre_vote(
        &mut self,
        request: VoteRequest<Types>,
        _: RPCOption,
    ) -> Result<VoteResponse<Types>, RPCError<Types>> {
        Ok(self.ask(&Question::PreVote(request)).await?)
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<Types>,
        snapshot: Snapshot,
        cancelled: impl Future<Output = ReplicationClosed> + Send + 'static,
        _: RPCOption,
    ) -> Result<SnapshotResponse<Types>, StreamingError<Types>> {
        let question = Question::Snapshot {
            vote,
            meta: snapshot.meta,
            rows: snapshot.snapshot,
        };
        tokio::select! {
            closed = cancelled => Err(closed.into()),
            answer = self.ask(&question) => Ok(answer?),
        }
    }

    async fn transfer_leader(
        &mut self,
        request: TransferLeaderRequest<Types>,
        _: RPCOption,
    ) -> Result<TransferLeaderResponse<Types>, RPCError<Types>> {
        Ok(self.ask(&Question::HandOver(request)).await?)
    }
}
