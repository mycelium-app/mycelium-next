#![allow(clippy::unwrap_used, unsafe_code)]

mod network;

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    slice,
    sync::{Arc, Mutex},
    time::Duration,
};

use network::{
    ARBITER, ATLAS, Name, Network, ORION, Trouble, WILLOW, anyone, eventually, id, name,
    set_machine,
};
use runtime_ledger::{
    NewChat,
    renewal::{MayRun, RENEW_EVERY, RightToRun},
};
use runtime_protocol::{
    id::{ChatId, Term},
    settings::Role,
};
use tokio::{
    task::JoinSet,
    time::{Instant, sleep, timeout},
};

const RUNNERS: [Name; 3] = [ATLAS, ORION, WILLOW];
const CONTROL_PLANE: [Name; 2] = [ATLAS, ORION];
const SIMULATED: Duration = Duration::from_secs(600);

type Rights = Arc<Mutex<BTreeMap<Name, RightToRun>>>;

thread_local! {
    static SYSTEM_RANDOM: RefCell<fastrand::Rng> = const { RefCell::new(fastrand::Rng::with_seed(0)) };
}

/// Takes the place of the system's random numbers, which openraft picks its
/// election timeouts from, so that on Linux each test goes the same way every
/// time.
///
/// # Safety
///
/// `buffer` holds `length` bytes, as for the function in libc.
#[unsafe(no_mangle)]
unsafe extern "C" fn getrandom(buffer: *mut u8, length: usize, _flags: u32) -> isize {
    let bytes = unsafe { slice::from_raw_parts_mut(buffer, length) };
    SYSTEM_RANDOM.with_borrow_mut(|random| random.fill(bytes));
    length.cast_signed()
}

#[derive(Clone)]
struct World {
    network: Network,
    rights: Rights,
    started: Instant,
    deleted: Arc<Mutex<BTreeSet<ChatId>>>,
    takeovers: Arc<Mutex<u32>>,
}

impl World {
    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn check(&self, seed: u64) {
        let rights = self.rights.lock().unwrap();
        let mut running: BTreeMap<ChatId, (Name, Term)> = BTreeMap::new();
        for (id, right) in rights.iter() {
            for owned in right.chats() {
                if right.may_run(owned.chat, owned.term, self.now()) == MayRun::No {
                    continue;
                }

                let other = running.insert(owned.chat, (*id, owned.term));
                assert!(
                    other.is_none(),
                    "seed {seed} at {:?}: {:?} and {other:?} both run {}",
                    self.now(),
                    (id, owned.term),
                    owned.chat
                );
            }
        }
    }
}

/// Renews the right to run through whichever control plane node it can reach.
async fn renew(world: World, me: Name) {
    let mut through = 0;
    loop {
        through += 1;
        let node = CONTROL_PLANE[through % 2];
        let (asked, request) = world
            .rights
            .lock()
            .unwrap()
            .entry(me)
            .or_default()
            .ask(world.now());
        if node == me || !world.network.is_cut(me, node) {
            let renewal = world
                .network
                .with(node, async |ledger| ledger.renew(&id(me), request).await)
                .await;
            let answered = node == me || !world.network.is_cut(me, node);
            if let Some(Ok(renewal)) = renewal.filter(|_| answered) {
                let mut rights = world.rights.lock().unwrap();
                rights.get_mut(&me).unwrap().renewed(asked, renewal);
            }
        }

        sleep(RENEW_EVERY / 4).await;
    }
}

/// Gives stranded chats to a random machine.
async fn watch_over(world: World, me: Name, mut random: fastrand::Rng) {
    loop {
        sleep(Duration::from_secs(1)).await;
        let to = RUNNERS[random.usize(0..RUNNERS.len())];
        let taken = world
            .network
            .with(me, async |ledger| {
                let mut taken = 0;
                for chat in ledger.stranded_chats().await.unwrap_or_default() {
                    let term = ledger.facts().unwrap().chats.get(&chat).map(|c| c.term);
                    if let Some(term) = term {
                        taken +=
                            u32::from(ledger.take_over(chat, term, &id(to), anyone).await.is_ok());
                    }
                }
                taken
            })
            .await;
        *world.takeovers.lock().unwrap() += taken.unwrap_or_default();
    }
}

/// Starts, moves and deletes chats, as people would.
async fn use_chats(world: World, me: Name, mut random: fastrand::Rng) {
    loop {
        sleep(Duration::from_millis(random.u64(500..8_000))).await;
        let owner = RUNNERS[random.usize(0..RUNNERS.len())];
        let action = random.u32(0..10);
        world
            .network
            .with(me, async |ledger| {
                let facts = ledger.facts().unwrap();
                let chats: Vec<_> = facts.chats.iter().collect();
                if action < 3 || chats.is_empty() {
                    let _ = ledger
                        .create_chat(ChatId::generate(), &NewChat::default(), &id(owner), anyone)
                        .await;
                    return;
                }

                let (chat, now) = chats[random.usize(0..chats.len())];
                match action {
                    3..=5 => {
                        let given_up = {
                            let mut rights = world.rights.lock().unwrap();
                            rights.get_mut(name(&now.owner)).map(|right| {
                                right.give_up(*chat, now.term);
                            })
                        };
                        if given_up.is_some() {
                            let _ = ledger.move_chat(*chat, now.term, &id(owner), anyone).await;
                        }
                    }
                    6 => {
                        if ledger.delete_chat(*chat, anyone).await.is_ok() {
                            world.deleted.lock().unwrap().insert(*chat);
                        }
                    }
                    _ => {
                        for (chat, holders) in &facts.deleted_chats {
                            for holder in holders {
                                let _ = ledger.confirm_deleted(*chat, holder).await;
                            }
                        }
                    }
                }
            })
            .await;
    }
}

async fn break_things(world: World, mut random: fastrand::Rng) {
    while world.now() < SIMULATED {
        sleep(Duration::from_millis(random.u64(1_000..45_000))).await;
        match random.u32(0..5) {
            0 => {
                let id = [ATLAS, ORION, ARBITER, WILLOW][random.usize(0..4)];
                world.network.cut_off(id);
            }
            1 => {
                let pairs = [(ATLAS, ORION), (ATLAS, ARBITER), (ORION, ARBITER)];
                let (one, other) = pairs[random.usize(0..pairs.len())];
                world.network.cut(one, other);
            }
            2 => {
                let id = [ATLAS, ORION, ARBITER][random.usize(0..3)];
                world.network.stop(id).await;
                sleep(Duration::from_millis(random.u64(0..40_000))).await;
                world.network.start(id).await;
            }
            3 => {
                let mut rights = world.rights.lock().unwrap();
                if let Some(right) = rights.get_mut(WILLOW) {
                    let stored = serde_json::to_string(right).unwrap();
                    *right = serde_json::from_str(&stored).unwrap();
                }
            }
            _ => world.network.heal(),
        }
    }
}

async fn simulate(seed: u64) -> u32 {
    let network = Network::three().await;
    network
        .change(ATLAS, async |ledger| {
            set_machine(ledger, WILLOW, Role::Worker).await
        })
        .await;
    network.trouble(
        seed,
        Trouble {
            lost: 5,
            repeated: 10,
            longest_delay: 400,
        },
    );
    let world = World {
        network,
        rights: Rights::default(),
        started: Instant::now(),
        deleted: Arc::default(),
        takeovers: Arc::default(),
    };
    let mut random = fastrand::Rng::with_seed(seed);
    let mut people = JoinSet::new();
    let mut machines = JoinSet::new();
    for id in RUNNERS {
        machines.spawn(renew(world.clone(), id));
    }

    for id in CONTROL_PLANE {
        machines.spawn(watch_over(world.clone(), id, random.fork()));
        people.spawn(use_chats(world.clone(), id, random.fork()));
    }

    let breaking = tokio::spawn(break_things(world.clone(), random.fork()));
    while !breaking.is_finished() {
        sleep(Duration::from_millis(100)).await;
        world.check(seed);
    }

    breaking.await.unwrap();
    people.shutdown().await;
    world.network.heal();
    world.network.trouble(seed, Trouble::default());
    timeout(Duration::from_secs(60), async {
        while world
            .network
            .change(ATLAS, async |ledger| {
                Ok::<_, ()>(ledger.set_secret("secret", None, Some("the end")).await)
            })
            .await
            .is_err()
        {}
    })
    .await
    .unwrap();
    machines.shutdown().await;
    eventually("both nodes to agree", || {
        let (one, other) = (world.network.facts(ATLAS), world.network.facts(ORION));
        (one.secrets.contains_key("secret") && one == other).then_some(())
    })
    .await;
    let facts = world.network.facts(ATLAS);
    for chat in world.deleted.lock().unwrap().iter() {
        assert!(
            !facts.chats.contains_key(chat),
            "seed {seed}: {chat} returned"
        );
    }

    for id in [ATLAS, ORION, ARBITER] {
        world.network.stop(id).await;
    }

    *world.takeovers.lock().unwrap()
}

#[tokio::test(start_paused = true)]
async fn no_chat_has_two_machines_and_no_deleted_chat_returns_seed_0() {
    simulate(0).await;
}

#[tokio::test(start_paused = true)]
async fn no_chat_has_two_machines_and_no_deleted_chat_returns_seed_1() {
    simulate(1).await;
}

#[tokio::test(start_paused = true)]
async fn no_chat_has_two_machines_and_no_deleted_chat_returns_seed_2() {
    simulate(2).await;
}

async fn simulate_many(seeds: std::ops::Range<u64>) {
    let mut takeovers = 0;
    for seed in seeds {
        let taken = simulate(seed).await;
        println!("seed {seed}: {taken} takeovers");
        takeovers += taken;
    }

    assert!(takeovers > 0);
}

#[tokio::test(start_paused = true)]
#[ignore = "takes minutes"]
async fn no_chat_has_two_machines_and_no_deleted_chat_returns_seeds_3_to_11() {
    simulate_many(3..12).await;
}

#[tokio::test(start_paused = true)]
#[ignore = "takes minutes"]
async fn no_chat_has_two_machines_and_no_deleted_chat_returns_seeds_12_to_20() {
    simulate_many(12..21).await;
}

#[tokio::test(start_paused = true)]
#[ignore = "takes minutes"]
async fn no_chat_has_two_machines_and_no_deleted_chat_returns_seeds_21_to_29() {
    simulate_many(21..30).await;
}
