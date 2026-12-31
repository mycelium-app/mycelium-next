use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    pin::pin,
    sync::Arc,
    time::Duration,
};

use runtime_ledger::{
    Outgoing,
    voter::{STREAM, Seat, Voter, VoterError},
};
use runtime_mesh::{Incoming, Mesh, Priority, RelayAddress};
use runtime_protocol::{
    id::MachineId,
    settings::{RELAYS_FOR_ARBITER, Relays},
    updates::{ArbiterOrder, UPDATES_FOR_ARBITER},
};
use runtime_update::Installation;
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    task::JoinSet,
    time::{interval, timeout},
};

use crate::{
    folder::{Folder, Joined},
    updates::Updates,
};

const CHECK_VOTERS_EVERY: Duration = Duration::from_secs(1);
const ANSWER_WITHIN: Duration = Duration::from_secs(60);
const ANSWERS_AT_ONCE_FOR_EACH: usize = 8;

type Telling = (Relays, oneshot::Sender<()>);

/// Votes until the storage fails, and updates `installation` when the leader says so.
pub async fn serve(
    mesh: Arc<Mesh>,
    mut joined: Joined,
    folder: &Folder,
    installation: Installation,
) -> Result<Infallible, VoterError> {
    let (voter, mut outgoing) =
        Voter::open(mesh.machine().clone(), Seat::Arbiter, &folder.ledger()).await?;
    voter.joined_through(joined.machine.clone());
    let voter = Arc::new(voter);
    let mut connected_to = None;
    let mut reported = None;
    let mut check_voters = interval(CHECK_VOTERS_EVERY);
    let mut asking = JoinSet::new();
    let mut answering = JoinSet::new();
    let mut places = BTreeMap::new();
    let (tell, mut tellings) = mpsc::channel::<Telling>(1);
    let updates = Arc::new(Updates::new(installation));
    let mut looking = pin!(updates.keep_looking());
    let mut has_voted = false;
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

                if !has_voted && is_voting(&voter, mesh.machine()) {
                    updates.started();
                    has_voted = true;
                }

                if connected_to.as_ref() != Some(&machines) {
                    mesh.set_network(joined.network(machines.clone()));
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
                    let me = mesh.machine().clone();
                    let answer = answer(me, voter.clone(), tell.clone(), updates.clone(), question);
                    answering.spawn(async move {
                        let _place = place;
                        timeout(ANSWER_WITHIN, answer).await
                    });
                }
            }
            Some((relays, saved)) = tellings.recv() => {
                if joined.told_relays.as_ref() != Some(&relays) {
                    let next = Joined {
                        told_relays: Some(relays),
                        ..joined.clone()
                    };
                    if let Err(error) = folder.save_joined(&next) {
                        eprintln!("The relays could not be saved: {error}");
                        continue;
                    }

                    joined = next;
                    let machines = connected_to.clone().unwrap_or_default();
                    mesh.set_network(joined.network(machines));
                }

                let _ = saved.send(());
            }
            Some(_) = asking.join_next() => {}
            never = &mut looking => match never {},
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
    if is_voting(voter, me) {
        format!("Voting with {others}.")
    } else {
        format!(
            "No leader found. Waiting for {others}. If you removed this arbiter from the network, \
             join again with an empty folder."
        )
    }
}

fn is_voting(voter: &Voter, me: &MachineId) -> bool {
    voter.voters().contains(me) && voter.is_in_touch()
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

async fn answer(
    me: MachineId,
    voter: Arc<Voter>,
    tell: mpsc::Sender<Telling>,
    updates: Arc<Updates>,
    incoming: Incoming,
) -> Result<(), VoterError> {
    let Incoming {
        from,
        name,
        mut stream,
    } = incoming;
    let is_for_arbiter = name == RELAYS_FOR_ARBITER || name == UPDATES_FOR_ARBITER;
    let is_from_voter = from != me && voter.voters().contains(&from);
    if name != STREAM && !(is_for_arbiter && is_from_voter) {
        return Ok(());
    }

    let Ok(question) = stream.question().await else {
        return Ok(());
    };
    let answer = if name == RELAYS_FOR_ARBITER {
        let Ok(relays) = serde_json::from_slice::<Relays>(&question) else {
            return Ok(());
        };

        let mut addresses = relays.addresses.iter();
        if !relays.use_public && !addresses.any(|it| it.parse::<RelayAddress>().is_ok()) {
            return Ok(());
        }

        let (saved, is_saved) = oneshot::channel();
        if tell.send((relays, saved)).await.is_err() || is_saved.await.is_err() {
            return Ok(());
        }

        Vec::new()
    } else if name == UPDATES_FOR_ARBITER {
        let Ok(order) = serde_json::from_slice::<ArbiterOrder>(&question) else {
            return Ok(());
        };
        if order != ArbiterOrder::Report && voter.leader() != Some(from) {
            return Ok(());
        }

        serde_json::to_vec(&updates.follow(order))?
    } else {
        voter.answer(&question).await?
    };
    let _ = stream.answer(&answer).await;
    Ok(())
}
