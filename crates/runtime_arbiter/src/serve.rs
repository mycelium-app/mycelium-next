use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    path::Path,
    sync::Arc,
    time::Duration,
};

use runtime_ledger::{
    Outgoing,
    voter::{STREAM, Seat, Voter, VoterError},
};
use runtime_mesh::{Incoming, Mesh, Priority};
use runtime_protocol::id::MachineId;
use tokio::{
    sync::Semaphore,
    task::JoinSet,
    time::{interval, timeout},
};

use crate::{folder::Joined, join::network};

const CHECK_VOTERS_EVERY: Duration = Duration::from_secs(1);
const ANSWER_WITHIN: Duration = Duration::from_secs(60);
const ANSWERS_AT_ONCE_FOR_EACH: usize = 8;

/// Votes until the storage fails.
pub async fn serve(
    mesh: Arc<Mesh>,
    joined: &Joined,
    ledger: &Path,
) -> Result<Infallible, VoterError> {
    let (voter, mut outgoing) = Voter::open(mesh.machine().clone(), Seat::Arbiter, ledger).await?;
    voter.joined_through(joined.machine.clone());
    let voter = Arc::new(voter);
    let mut connected_to = None;
    let mut reported = None;
    let mut check_voters = interval(CHECK_VOTERS_EVERY);
    let mut asking = JoinSet::new();
    let mut answering = JoinSet::new();
    let mut places = BTreeMap::new();
    loop {
        tokio::select! {
            _ = check_voters.tick() => {
                let mut machines = voter.members();
                machines.remove(mesh.machine());
                let status = status(&voter, mesh.machine(), &machines);
                if reported.as_ref() != Some(&status) {
                    eprintln!("{status}");
                    reported = Some(status);
                }

                if connected_to.as_ref() != Some(&machines) {
                    mesh.set_network(network(machines.clone(), &joined.relays));
                    connected_to = Some(machines);
                }
            }
            Some(question) = outgoing.recv() => {
                asking.spawn(ask(mesh.clone(), question));
            }
            question = mesh.accept() => {
                let places = places
                    .entry(question.from.clone())
                    .or_insert_with(|| Arc::new(Semaphore::new(ANSWERS_AT_ONCE_FOR_EACH)));
                if let Ok(place) = places.clone().try_acquire_owned() {
                    let answer = answer(voter.clone(), question);
                    answering.spawn(async move {
                        let _place = place;
                        timeout(ANSWER_WITHIN, answer).await
                    });
                }
            }
            Some(_) = asking.join_next() => {}
            Some(answered) = answering.join_next() => {
                if let Ok(Ok(Err(error @ (VoterError::Storage(_) | VoterError::Stopped(_))))) = answered {
                    return Err(error);
                }
            }
        }
    }
}

fn status(voter: &Voter, me: &MachineId, others: &BTreeSet<MachineId>) -> String {
    let others: Vec<_> = others.iter().map(MachineId::as_str).collect();
    let others = others.join(", ");
    if voter.voters().contains(me) && voter.is_in_touch() {
        format!("Voting with {others}.")
    } else {
        format!(
            "No leader found. Waiting for {others}. If you removed this arbiter from the network, \
             join again with an empty folder."
        )
    }
}

async fn ask(mesh: Arc<Mesh>, outgoing: Outgoing) {
    let Outgoing {
        to,
        question,
        mut reply,
    } = outgoing;
    let answer = tokio::select! {
        () = reply.closed() => return,
        answer = mesh.ask(&to, STREAM, Priority::High, &question) => answer,
    };
    if let Ok(answer) = answer {
        let _ = reply.send(answer);
    }
}

async fn answer(voter: Arc<Voter>, incoming: Incoming) -> Result<(), VoterError> {
    let Incoming {
        name, mut stream, ..
    } = incoming;
    if name != STREAM {
        return Ok(());
    }

    let Ok(question) = stream.question().await else {
        return Ok(());
    };
    let answer = voter.answer(&question).await?;
    let _ = stream.answer(&answer).await;
    Ok(())
}
